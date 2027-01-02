use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use noa_gpui_core::style::{
    AlignItems, FlexDirection, Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Container, ControlSize, Label, Pressable, RowSelectionChanged,
    ScrollView, SegmentedControl, SelectionMode, TableColumn, TableData, TableView, TextArea,
    TextChanged, TextView, Tone,
};
use noa_gpui_core::{Message, Style, UiTree, WidgetId};
use noa_gpui_text::TextStore;
use web_preview::error::{ErrorCode, Result};
use web_preview::feedback::send::{AgentPane, Courier, CourierEvent};
use web_preview::limits::{MAX_COMMENT_CHARS, MAX_PROMPT_BYTES};
use web_preview::model::{Feedback, Mark, PromptDraft};
use web_preview::review::{Progress, Seen};
use web_preview::wire::Request;

use super::panel::{Action, FarHost, Mode, Panel, UiState};
use super::review::{Conversation, Handing, counted, look_of, not_handed_over};
use crate::appearance::{font, space};
use crate::chrome::destructive;
use crate::chrome::emphasis::{Emphasis, button};
use crate::chrome::look::{Look, state_mark};
use crate::chrome::text::Text;

const ROW_HEIGHT: f32 = 40.0;
const HEADER_HEIGHT: f32 = 30.0;
const MOST_ROWS: usize = 5;
const PROMPT_HEIGHT: f32 = 200.0;

const HOW_TO_MARK: &str = "「注釈」を押すとページが止まります。要素をクリックするか、範囲をドラッグして注釈を付けてください";
const HOW_TO_MARK_NOW: &str =
    "止まったページの要素をクリックするか、範囲をドラッグして注釈を付けてください";
const DELETE: &str = "注釈を削除";
const CONFIRM_DELETE: &str = "もう一度押すと削除";
const COMPOSING: &str = "プロンプトを作っています…";
const NO_PANES_IN_A_DEMO: &str = "デモ表示では送信先のペインを調べません";

type Wake = Arc<dyn Fn() + Send + Sync>;

fn no_panes_of(host: &str) -> String {
    format!(
        "{host} のペインにはまだ送信できません。{}",
        whose_pictures(host)
    )
}

fn whose_pictures(host: &str) -> String {
    format!("コピーしたプロンプトにある画像のパスは、{host} のものです")
}

trait Post {
    fn list(&self, identity: &Path);
    fn send(&self, pane: &AgentPane, text: String);
    fn poll(&self) -> Vec<CourierEvent>;
}

impl Post for Courier {
    fn list(&self, identity: &Path) {
        Courier::list(self, identity);
    }

    fn send(&self, pane: &AgentPane, text: String) {
        Courier::send(self, pane, text);
    }

    fn poll(&self) -> Vec<CourierEvent> {
        Courier::poll(self)
    }
}

type StartPost = Box<dyn Fn(Wake) -> Box<dyn Post>>;

#[derive(Clone, PartialEq)]
struct Row {
    number: String,
    target: String,
    comment: String,
    look: Look,
}

struct Noted {
    rows: Vec<Row>,
}

const STATE_COLUMN: usize = 1;
const COMMENT_COLUMN: usize = 2;
const NO_COMMENT: &str = "（コメントなし）";

pub(super) fn number_of(feedback: &Feedback, id: u64) -> Option<String> {
    let row = feedback.annotations.iter().position(|a| a.id == id)?;
    Some(Noted::of(feedback).rows.swap_remove(row).number)
}

impl Noted {
    fn of(feedback: &Feedback) -> Self {
        let mut frames: Vec<(u64, usize)> = Vec::new();
        let rows = feedback.annotations.iter().map(|annotation| {
            let screen = match frames.iter().position(|(id, _)| *id == annotation.frame) {
                Some(screen) => screen,
                None => {
                    frames.push((annotation.frame, 0));
                    frames.len() - 1
                }
            };
            frames[screen].1 += 1;
            let target = match &annotation.mark {
                Mark::Element(element) => element.selector.clone(),
                Mark::Region(rect) => format!("範囲 {:.0}×{:.0}", rect.width, rect.height),
            };
            let comment = annotation.comment.lines().next().unwrap_or_default();
            Row {
                number: format!("{}-{}", screen + 1, frames[screen].1),
                target,
                comment: comment.to_owned(),
                look: look_of(&annotation.review),
            }
        });
        Self {
            rows: rows.collect(),
        }
    }
}

impl TableData for Noted {
    fn row_count(&self) -> usize {
        self.rows.len()
    }

    fn cell(&self, row: usize, column: usize) -> Cow<'_, str> {
        let row = &self.rows[row];
        match column {
            STATE_COLUMN => row.look.label.as_ref().into(),
            COMMENT_COLUMN if row.comment.trim().is_empty() => NO_COMMENT.into(),
            COMMENT_COLUMN => row.comment.as_str().into(),
            _ => row.number.as_str().into(),
        }
    }

    fn cell_detail(&self, row: usize, column: usize) -> Option<Cow<'_, str>> {
        (column == COMMENT_COLUMN).then(|| self.rows[row].target.as_str().into())
    }

    fn cell_dot(&self, row: usize, column: usize) -> Option<Tone> {
        let tone = self.rows[row].look.tone;
        (column == STATE_COLUMN && tone != Tone::Neutral).then_some(tone)
    }
}

struct Editor {
    section: WidgetId,
    title: WidgetId,
    area: WidgetId,
    length: WidgetId,
    save: WidgetId,
    delete: WidgetId,
    drafts: HashMap<u64, String>,
    armed: Option<u64>,
}

struct Notes {
    summary: WidgetId,
    table: WidgetId,
    rows: Vec<Row>,
    editor: Editor,
    handing: Handing,
    conversation: Conversation,
}

impl Notes {
    fn build(tree: &mut UiTree, parent: WidgetId, below: WidgetId) -> Self {
        let section = tree.insert(Some(parent), group());
        tree.insert(Some(section), Text::Heading.label("注釈"));
        let summary = tree.insert(Some(section), Text::Note.label("").wrap(true));
        let table = tree.insert(
            Some(section),
            TableView::new(
                vec![
                    TableColumn::new("番号", font(44.0)),
                    TableColumn::new("状態", font(88.0)),
                    TableColumn::new("コメントと対象", font(120.0)).flex(1.0),
                ],
                Noted { rows: Vec::new() },
            )
            .selection_mode(SelectionMode::Single)
            .row_height(font(ROW_HEIGHT)),
        );
        tree.set_accessible_label(table, "注釈の一覧");
        let handing = Handing::build(tree, section);

        let conversation = Conversation::build(tree, parent, below);

        let section = tree.insert(Some(parent), group());
        let title = tree.insert(Some(section), Text::Note.label(""));
        let area = tree.insert(
            Some(section),
            TextArea::new("直してほしいこと").min_lines(3),
        );
        tree.set_accessible_label(area, "選択した注釈のコメント");
        let actions = tree.insert(Some(section), actions());
        let save = tree.insert(
            Some(actions),
            button("コメントを保存", Emphasis::Normal).control_size(ControlSize::Small),
        );
        let delete = tree.insert(
            Some(actions),
            destructive::button(DELETE).control_size(ControlSize::Small),
        );
        destructive::set_armed(tree, delete, false);
        let length = tree.insert(Some(section), Text::Note.label("").wrap(true));
        Self {
            summary,
            table,
            rows: Vec::new(),
            handing,
            conversation,
            editor: Editor {
                section,
                title,
                area,
                length,
                save,
                delete,
                drafts: HashMap::new(),
                armed: None,
            },
        }
    }

    fn sync(&mut self, tree: &mut UiTree, text: &mut TextStore, state: &UiState) {
        let annotations = &state.feedback.annotations;
        let count = annotations.len();
        let summary = match (count, state.mode) {
            (0, Mode::Browse) => HOW_TO_MARK.to_owned(),
            (0, Mode::Annotate) => HOW_TO_MARK_NOW.to_owned(),
            _ => format!("{count} 件{}。番号は「止めた画面-枠」です", counted(state)),
        };
        set_label(tree, self.summary, summary);
        tree.set_hidden(self.table, count == 0);

        let rows = Noted::of(&state.feedback).rows;
        let chosen = state
            .selected
            .and_then(|id| annotations.iter().position(|a| a.id == id));
        let changed = rows != self.rows;
        if changed {
            self.rows = rows.clone();
        }
        tree.update::<TableView, _>(self.table, |table, cx| {
            if changed {
                let shown = count.min(MOST_ROWS) as f32;
                table.set_height(cx, Some(font(HEADER_HEIGHT + ROW_HEIGHT * shown)));
                table.set_data(cx, Noted { rows });
            }
            if table.selected_rows() != Vec::from_iter(chosen) {
                table.select_rows(cx, chosen);
            }
        });
        self.sync_editor(tree, state, chosen);
        let has_unsaved = annotations.iter().any(|a| {
            a.review.progress == Progress::Written && self.editor.drafts.contains_key(&a.id)
        });
        self.handing.sync(tree, state, has_unsaved);
        self.conversation.sync(tree, text, state);
    }

    fn sync_editor(&mut self, tree: &mut UiTree, state: &UiState, row: Option<usize>) {
        let editor = &mut self.editor;
        if state.feedback.revision > 0 {
            editor.drafts.retain(|id, draft| {
                let mut annotations = state.feedback.annotations.iter();
                annotations.any(|a| a.id == *id && a.comment != *draft)
            });
        }
        let annotation = state.chosen();
        if editor.armed != annotation.map(|a| a.id) {
            editor.armed = None;
        }
        show_delete(tree, editor.delete, editor.armed.is_some());
        tree.set_hidden(editor.section, annotation.is_none());
        let (Some(annotation), Some(row)) = (annotation, row) else {
            return;
        };
        let draft = editor.drafts.get(&annotation.id);
        let comment = draft.unwrap_or(&annotation.comment).clone();
        let length = comment.chars().count();
        let Row { number, target, .. } = &self.rows[row];
        let whose = match annotation.review.is_raised_by_the_agent() {
            true => "（エージェントが付けたもの）",
            false => "",
        };
        set_label(
            tree,
            editor.title,
            format!("注釈 {number}{whose}: {target}"),
        );
        let state_of_comment = if length > MAX_COMMENT_CHARS {
            format!(
                "コメントが上限を {} 文字超えています",
                length - MAX_COMMENT_CHARS
            )
        } else if draft.is_some() {
            "保存していない変更があります。保存するとプロンプトに入ります".into()
        } else {
            String::new()
        };
        let is_the_agents = annotation.review.is_raised_by_the_agent();
        tree.set_hidden(editor.area, is_the_agents);
        tree.set_hidden(editor.save, is_the_agents);
        tree.set_hidden(editor.length, state_of_comment.is_empty());
        set_label(tree, editor.length, state_of_comment);
        tree.set_enabled(editor.save, draft.is_some() && length <= MAX_COMMENT_CHARS);
        tree.update::<TextArea, _>(editor.area, |area, cx| area.set_text(cx, comment));
    }

    fn handle(&mut self, message: &Message, tree: &UiTree, state: &UiState) -> Vec<Action> {
        let mut reviewed = self.handing.handle(message, state);
        reviewed.extend(self.conversation.handle(message, state));
        if !reviewed.is_empty() {
            return reviewed;
        }
        let editor = &mut self.editor;
        let source = message.source;
        if source == self.table && message.downcast_ref::<RowSelectionChanged>().is_some() {
            let row = tree
                .get::<TableView>(self.table)
                .and_then(|table| table.selected_rows().first().copied());
            let id = row
                .and_then(|row| state.feedback.annotations.get(row))
                .map(|a| a.id);
            return vec![Action::Select(id)];
        }
        let Some(annotation) = state.chosen() else {
            return Vec::new();
        };
        let id = annotation.id;
        if source == editor.area
            && let Some(TextChanged(text)) = message.downcast_ref::<TextChanged>()
        {
            editor.armed = None;
            editor.drafts.insert(id, text.clone());
        } else if pressed(message, editor.save)
            && let Some(comment) = editor.drafts.get(&id).cloned()
        {
            editor.armed = None;
            return vec![Action::Request(Request::FeedbackEdit { id, comment })];
        } else if pressed(message, editor.delete) {
            if editor.armed.take() == Some(id) {
                return vec![Action::Request(Request::FeedbackDelete { id })];
            }
            editor.armed = Some(id);
        }
        Vec::new()
    }
}

fn show_delete(tree: &mut UiTree, delete: WidgetId, armed: bool) {
    let label = if armed { CONFIRM_DELETE } else { DELETE };
    let changed = tree
        .get::<Button>(delete)
        .is_some_and(|button| button.label() != label);
    if changed {
        tree.update::<Button, _>(delete, |button, cx| {
            button.set_label(cx, label);
        });
        destructive::set_armed(tree, delete, armed);
    }
}

struct Prompt {
    reason: WidgetId,
    view: WidgetId,
    about: WidgetId,
    again: WidgetId,
    composed: Option<PromptDraft>,
    put_aside: Option<(PromptDraft, String)>,
    awaits_the_list: bool,
    asked_for: Option<u64>,
}

impl Prompt {
    fn build(tree: &mut UiTree, parent: WidgetId) -> Self {
        let section = tree.insert(Some(parent), group());
        tree.insert(Some(section), Text::Heading.label("プロンプト"));
        let reason = tree.insert(Some(section), Text::Note.label("").wrap(true));
        let view = tree.insert(Some(section), TextView::new(font(PROMPT_HEIGHT)));
        tree.set_accessible_label(view, "送信するプロンプト");
        let about = tree.insert(Some(section), Text::Note.label("").wrap(true));
        let row = tree.insert(Some(section), actions());
        let again = tree.insert(
            Some(row),
            button("プロンプトを作り直す", Emphasis::Normal).control_size(ControlSize::Small),
        );
        Self {
            reason,
            view,
            about,
            again,
            composed: None,
            put_aside: None,
            awaits_the_list: false,
            asked_for: None,
        }
    }

    fn sync(&mut self, tree: &mut UiTree, state: &UiState) -> bool {
        let mut says_something_new = false;
        let draft = match &state.prompt {
            Some(Ok(draft)) => Some(draft),
            _ => None,
        };
        self.awaits_the_list =
            draft.is_none() && state.feedback.revision == 0 && self.is_edited(tree);
        if self.composed.as_ref() != draft && !self.awaits_the_list {
            if let Some(composed) = self.composed.take() {
                self.put_aside = Some((composed, self.text(tree).to_owned()));
            }
            self.composed = draft.cloned();
            let text = match draft {
                Some(draft) => {
                    let last = self.put_aside.take();
                    let kept = last.and_then(|(last, text)| rewritten_for(&last, text, draft));
                    says_something_new = kept.is_none();
                    kept.unwrap_or_else(|| draft.text.clone())
                }
                None => String::new(),
            };
            tree.update::<TextView, _>(self.view, |view, cx| {
                view.set_text(cx, text);
                view.select(cx, 0..0);
            });
        }
        let reason = match &state.prompt {
            Some(Ok(_)) => None,
            _ if !state.feedback.annotations.is_empty() && !has_something_to_send(state) => Some(
                "渡す注釈はありません。すべてあなたの返事を待っているか、完了しています".to_owned(),
            ),
            _ if state.feedback.annotations.is_empty() => {
                Some("注釈を付けると、ここにプロンプトができます".to_owned())
            }
            Some(Err(error)) => Some(error.message.clone()),
            None if state.lost.is_some() => Some("接続が切れています".into()),
            None => Some(COMPOSING.into()),
        };
        let failed = matches!(&state.prompt, Some(Err(error)) if error.code != ErrorCode::TooLarge);
        tree.set_hidden(self.again, !failed || !has_something_to_send(state));
        tree.set_hidden(self.reason, reason.is_none());
        tree.set_hidden(self.view, reason.is_some());
        tree.set_hidden(self.about, reason.is_some());
        set_label(tree, self.reason, reason.unwrap_or_default());
        if let Some(draft) = &self.composed {
            let about = about_prompt(self.text(tree).len(), draft);
            set_label(tree, self.about, about);
        }
        says_something_new
    }

    fn text<'a>(&self, tree: &'a UiTree) -> &'a str {
        tree.get::<TextView>(self.view).map_or("", TextView::text)
    }

    fn is_edited(&self, tree: &UiTree) -> bool {
        let composed = self.composed.as_ref();
        composed.is_some_and(|draft| draft.text != self.text(tree))
    }

    fn to_copy(&self, tree: &UiTree) -> Option<String> {
        self.composed.as_ref().filter(|_| !self.awaits_the_list)?;
        let text = self.text(tree);
        (!text.trim().is_empty()).then(|| text.to_owned())
    }

    fn to_send(&self, tree: &UiTree) -> Option<String> {
        self.to_copy(tree)
            .filter(|text| text.len() <= MAX_PROMPT_BYTES)
    }

    fn forget_a_request_without_its_list(&mut self, state: &UiState) {
        if !has_a_list(state) {
            self.asked_for = None;
        }
    }

    fn wanted_now(&mut self, state: &UiState) -> bool {
        let revision = state.feedback.revision;
        let announced = state.view.as_ref().map(|view| view.feedback_revision);
        let outdated = match &state.prompt {
            None => true,
            Some(Err(error)) => error.code == ErrorCode::Conflict,
            Some(Ok(_)) => false,
        };
        let wanted = !state.demo
            && has_a_list(state)
            && outdated
            && announced.is_some_and(|announced| announced <= revision)
            && self.asked_for != Some(revision);
        if wanted {
            self.asked_for = Some(revision);
        }
        wanted
    }
}

fn rewritten_for(last: &PromptDraft, text: String, next: &PromptDraft) -> Option<String> {
    let rewritten = |text: String| {
        let pictures = last.screenshots.iter().zip(&next.screenshots);
        pictures.fold(text, |text, (last, next)| {
            text.replace(
                last.to_string_lossy().as_ref(),
                next.to_string_lossy().as_ref(),
            )
        })
    };
    let says_the_same = last.screenshots.len() == next.screenshots.len()
        && rewritten(last.text.clone()) == next.text;
    says_the_same.then(|| rewritten(text))
}

fn has_something_to_send(state: &UiState) -> bool {
    let mut annotations = state.feedback.annotations.iter();
    annotations.any(|a| a.review.progress.waits_for_the_agent())
}

fn has_a_list(state: &UiState) -> bool {
    state.lost.is_none() && has_something_to_send(state)
}

fn about_prompt(bytes: usize, draft: &PromptDraft) -> String {
    let mut about = match bytes.checked_sub(MAX_PROMPT_BYTES) {
        Some(over) if over > 0 => {
            format!("上限を {over} バイト超えているため送信できません。コピーはできます")
        }
        _ => format!("{bytes} / {MAX_PROMPT_BYTES} バイト"),
    };
    if draft.shortened {
        about.push_str("。長い項目は短くしてあります");
    }
    about
}

#[derive(Debug, PartialEq)]
enum Listing {
    Closed,
    Waiting,
    Failed(String),
    Listed(Vec<AgentPane>),
}

struct Delivery {
    menu: WidgetId,
    panes: WidgetId,
    rows: Vec<(WidgetId, AgentPane)>,
    listing: Listing,
    listing_shown: bool,
    send: WidgetId,
    copy: WidgetId,
    hint: WidgetId,
    outcome: WidgetId,
    chosen: Option<AgentPane>,
    sending: Option<(AgentPane, Vec<Seen>)>,
    result: Option<Look>,
    start: StartPost,
    post: Option<Box<dyn Post>>,
}

impl Delivery {
    fn build(tree: &mut UiTree, parent: WidgetId, start: StartPost) -> Self {
        let section = tree.insert(Some(parent), group());
        tree.insert(Some(section), Text::Heading.label("送信先"));
        let row = tree.insert(Some(section), actions());
        let menu = tree.insert(
            Some(row),
            button("ペインを選ぶ", Emphasis::Normal).control_size(ControlSize::Small),
        );
        let panes = tree.insert(Some(section), group());
        let row = tree.insert(Some(section), actions());
        let send = tree.insert(Some(row), button("送信", Emphasis::Primary));
        let copy = tree.insert(Some(row), button("コピー", Emphasis::Normal));
        let hint = tree.insert(Some(section), Text::Note.label("").wrap(true));
        let outcome = tree.insert(Some(section), Text::Body.label("").wrap(true));
        Self {
            menu,
            panes,
            rows: Vec::new(),
            listing: Listing::Closed,
            listing_shown: false,
            send,
            copy,
            hint,
            outcome,
            chosen: None,
            sending: None,
            result: None,
            start,
            post: None,
        }
    }

    fn sync(
        &mut self,
        tree: &mut UiTree,
        text: &mut TextStore,
        prompt: &Prompt,
        host: Option<&FarHost>,
    ) {
        if !self.listing_shown {
            self.show_listing(tree, text);
            self.listing_shown = true;
        }
        let menu = match &self.chosen {
            Some(pane) => format!("{}（変更）", title_of(pane)),
            None => "ペインを選ぶ".into(),
        };
        tree.update::<Button, _>(self.menu, |button, cx| {
            button.set_label(cx, menu);
        });

        let sendable = prompt.to_send(tree).is_some();
        let copyable = prompt.to_copy(tree).is_some();
        tree.set_enabled(self.copy, copyable);
        tree.set_enabled(
            self.send,
            sendable && self.usable_pane().is_some() && self.sending.is_none(),
        );
        let refusal = self.chosen.as_ref().and_then(|pane| pane.refusal.as_ref());
        let hint = if let Some((pane, _)) = &self.sending {
            format!("{}へ送信しています…", title_of(pane))
        } else if let Some(refusal) = refusal {
            format!("送信できません: {refusal}。ペインの一覧を開くと調べ直します")
        } else if sendable && self.chosen.is_none() {
            "送信先のペインを選ぶと送信できます".into()
        } else {
            String::new()
        };
        let hint = match host {
            None => hint,
            Some(FarHost { name, noa: None }) => no_panes_of(name),
            Some(FarHost { name, .. }) if hint.is_empty() => whose_pictures(name),
            Some(FarHost { name, .. }) => format!("{hint}\n{}", whose_pictures(name)),
        };
        tree.set_hidden(self.hint, hint.is_empty());
        set_label(tree, self.hint, hint);

        tree.set_hidden(self.outcome, self.result.is_none());
        if let Some(result) = &self.result {
            let ink = result.ink(tree.theme());
            let words = result.label.clone();
            set_label(tree, self.outcome, words);
            tree.update::<Label, _>(self.outcome, |label, cx| label.set_color(cx, ink));
        }
    }

    fn usable_pane(&self) -> Option<&AgentPane> {
        self.chosen.as_ref().filter(|pane| pane.refusal.is_none())
    }

    fn show_listing(&mut self, tree: &mut UiTree, text: &mut TextStore) {
        for child in tree.children(self.panes).to_vec() {
            tree.remove(child, text);
        }
        self.rows.clear();
        tree.set_hidden(self.panes, self.listing == Listing::Closed);
        let note = match &self.listing {
            Listing::Closed => return,
            Listing::Waiting => {
                let look = Look::new(Tone::Neutral, "ペインを調べています…");
                state_mark(tree, self.panes, look);
                return;
            }
            Listing::Failed(reason) => reason,
            Listing::Listed(panes) if panes.is_empty() => {
                "エージェントが動いているペインはありません。コピーは使えます"
            }
            Listing::Listed(panes) => {
                for pane in panes {
                    let is_chosen = self.chosen.as_ref().is_some_and(|c| same_pane(c, pane));
                    let row = pane_row(tree, self.panes, pane, is_chosen);
                    self.rows.push((row, pane.clone()));
                }
                return;
            }
        };
        tree.insert(Some(self.panes), Text::Note.label(note).wrap(true));
    }

    fn show(&mut self, listing: Listing) {
        self.listing = listing;
        self.listing_shown = false;
    }

    fn handle(
        &mut self,
        message: &Message,
        tree: &mut UiTree,
        state: &UiState,
        prompt: &Prompt,
    ) -> Vec<Action> {
        if pressed(message, self.menu) {
            return self.toggle_menu(state);
        }
        if message.downcast_ref::<ButtonClicked>().is_some()
            && let Some((_, pane)) = self.rows.iter().find(|(row, _)| *row == message.source)
            && pane.refusal.is_none()
        {
            self.chosen = Some(pane.clone());
            self.result = None;
            self.show(Listing::Closed);
            tree.set_focus(Some(self.menu));
        } else if pressed(message, self.copy)
            && let Some(text) = prompt.to_copy(tree)
        {
            return vec![Action::Copy(text)];
        } else if pressed(message, self.send)
            && self.sending.is_none()
            && let (Some(post), Some(pane), Some(text)) =
                (&self.post, self.usable_pane(), prompt.to_send(tree))
        {
            post.send(pane, text);
            self.sending = Some((pane.clone(), not_handed_over(state)));
            self.result = None;
        }
        Vec::new()
    }

    fn toggle_menu(&mut self, state: &UiState) -> Vec<Action> {
        if self.listing != Listing::Closed {
            self.show(Listing::Closed);
            return Vec::new();
        }
        if state.demo {
            return vec![Action::Notice(NO_PANES_IN_A_DEMO.into())];
        }
        if let Some(host) = state.host_without_its_noa() {
            return vec![Action::Notice(no_panes_of(&host.name))];
        }
        let Some(view) = &state.view else {
            return vec![Action::Notice("接続してから選んでください".into())];
        };
        let post = self
            .post
            .get_or_insert_with(|| (self.start)(state.wake.clone()));
        post.list(&view.identity);
        self.show(Listing::Waiting);
        Vec::new()
    }

    fn woken(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        for event in self
            .post
            .iter()
            .flat_map(|post| post.poll())
            .collect::<Vec<_>>()
        {
            match event {
                CourierEvent::Panes(Ok(panes)) => {
                    if let Some(chosen) = &self.chosen {
                        self.chosen = panes.iter().find(|pane| same_pane(pane, chosen)).cloned();
                    }
                    if self.listing != Listing::Closed {
                        self.show(Listing::Listed(panes));
                    }
                }
                CourierEvent::Panes(Err(error)) => {
                    self.chosen = None;
                    self.show(Listing::Failed(error.message));
                }
                CourierEvent::Sent { pane, result } => {
                    let Some((sent, seen)) = self.sending.take_if(|(sent, _)| sent.id == pane)
                    else {
                        continue;
                    };
                    let title = title_of(&sent);
                    if result.is_ok() {
                        actions.push(Action::Notice(format!("{title}へプロンプトを送信しました")));
                        if !seen.is_empty() {
                            actions.push(Action::Request(Request::FeedbackHand { seen }));
                        }
                    }
                    self.result = Some(outcome(&title, &result));
                }
            }
        }
        actions
    }
}

pub(super) fn outcome(title: &str, result: &Result<()>) -> Look {
    let (tone, words) = match result {
        Ok(()) => (Tone::Success, "送信しました"),
        Err(error) if error.code == ErrorCode::OutcomeUnknown => {
            (Tone::Warning, error.message.as_str())
        }
        Err(error) => (Tone::Critical, error.message.as_str()),
    };
    Look::new(tone, format!("{title}: {words}"))
}

fn same_pane(one: &AgentPane, other: &AgentPane) -> bool {
    (one.id, &one.instance, &one.kind) == (other.id, &other.instance, &other.kind)
}

fn title_of(pane: &AgentPane) -> String {
    let kind = if pane.kind.is_empty() {
        "不明なエージェント"
    } else {
        &pane.kind
    };
    if pane.name == pane.kind {
        format!("{kind} #{}", pane.id)
    } else {
        format!("{kind} #{} {}", pane.id, pane.name)
    }
}

fn pane_row(tree: &mut UiTree, parent: WidgetId, pane: &AgentPane, chosen: bool) -> WidgetId {
    let title = title_of(pane);
    let place = if pane.here {
        "この worktree".to_owned()
    } else {
        pane.cwd.clone()
    };
    let about = match &pane.refusal {
        Some(refusal) => format!("{place} · 選べません: {refusal}"),
        None => place,
    };
    let row = tree.insert(
        Some(parent),
        Pressable::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(2.0),
            padding: LayoutRect {
                left: length(space(8.0)),
                right: length(space(8.0)),
                top: length(space(6.0)),
                bottom: length(space(6.0)),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            flex_shrink: 0.0,
            ..Style::default()
        })
        .label(format!("{title}、{about}"))
        .selected(chosen),
    );
    tree.insert(Some(row), Text::Body.label(title).wrap(true));
    tree.insert(Some(row), Text::Note.label(about).wrap(true));
    tree.set_enabled(row, pane.refusal.is_none());
    row
}

pub(crate) struct FeedbackPanel {
    /// Whether the last key or press came from the keyboard.
    pub by_keyboard: bool,
    root: WidgetId,
    notes: Notes,
    prompt: Prompt,
    delivery: Delivery,
    on_screen: bool,
    wake: Wake,
}

impl FeedbackPanel {
    fn with_post(tree: &mut UiTree, parent: WidgetId, state: &UiState, start: StartPost) -> Self {
        let pane = tree.insert(Some(parent), Container::column().grow(1.0));
        let root = tree.insert(
            Some(pane),
            ScrollView::new(Style {
                flex_direction: FlexDirection::Column,
                flex_grow: 1.0,
                flex_basis: length(0.0),
                gap: gap(18.0),
                min_size: LayoutSize {
                    width: length(0.0),
                    height: length(0.0),
                },
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                padding: LayoutRect {
                    left: length(space(12.0)),
                    right: length(space(12.0)),
                    top: length(space(12.0)),
                    bottom: length(space(12.0)),
                },
                ..Style::default()
            }),
        );
        Self {
            by_keyboard: false,
            root,
            notes: Notes::build(tree, root, pane),
            prompt: Prompt::build(tree, root),
            delivery: Delivery::build(tree, root, start),
            on_screen: false,
            wake: state.wake.clone(),
        }
    }
}

impl FeedbackPanel {
    #[cfg(test)]
    pub fn conversation_widgets(&self) -> [WidgetId; 4] {
        self.notes.conversation.widgets()
    }

    #[cfg(test)]
    pub fn list(&self) -> WidgetId {
        self.notes.table
    }

    #[cfg(test)]
    pub fn last_words(&self) -> Option<WidgetId> {
        self.notes.conversation.last_words()
    }

    pub fn fit(&mut self, tree: &mut UiTree) -> bool {
        let Some(column) = tree.parent(self.root) else {
            return false;
        };
        self.notes.conversation.fit(tree, column)
    }

    pub fn bring_up_the_talk(&mut self, tree: &mut UiTree) -> bool {
        let conversation = &mut self.notes.conversation;
        conversation.bring_up(tree, self.root, self.by_keyboard)
    }

    pub fn has_an_edited_prompt(&self, tree: &UiTree) -> bool {
        self.prompt.is_edited(tree)
    }
}

impl Panel for FeedbackPanel {
    fn build(tree: &mut UiTree, parent: WidgetId, state: &UiState) -> Self {
        let noa = state.noa_of_the_host().cloned();
        let start: StartPost = Box::new(move |wake| {
            Box::new(match &noa {
                Some(noa) => Courier::to_the_host(noa.clone(), wake),
                None => Courier::start(wake),
            })
        });
        Self::with_post(tree, parent, state, start)
    }

    fn sync(&mut self, tree: &mut UiTree, text: &mut TextStore, state: &UiState) {
        self.notes.sync(tree, text, state);
        if self.prompt.sync(tree, state) {
            self.delivery.result = None;
        }
        let host = state.far_host.as_ref();
        self.delivery.sync(tree, text, &self.prompt, host);
    }

    fn handle(&mut self, message: &Message, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        if pressed(message, self.prompt.again) {
            return vec![Action::Request(Request::FeedbackPrompt)];
        }
        let mut actions = self.notes.handle(message, tree, state);
        actions.extend(self.delivery.handle(message, tree, state, &self.prompt));
        actions
    }

    fn woken(&mut self, _tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        let mut actions = self.delivery.woken();
        self.prompt.forget_a_request_without_its_list(state);
        if self.on_screen && self.prompt.wanted_now(state) {
            actions.push(Action::Request(Request::FeedbackPrompt));
        }
        actions
    }

    fn placed(&mut self, tree: &UiTree) {
        let on_screen = tree.is_visible(self.root);
        if on_screen && !self.on_screen {
            (self.wake)();
        }
        self.on_screen = on_screen;
        self.notes.conversation.placed(tree);
    }
}

pub(super) fn pressed(message: &Message, button: WidgetId) -> bool {
    message.source == button && message.downcast_ref::<ButtonClicked>().is_some()
}

/// Leaves the keyboard on the segment it has reached while the selection stays the same.
pub(super) fn select_segment(tree: &mut UiTree, control: WidgetId, segment: usize) {
    tree.update::<SegmentedControl, _>(control, |control, cx| {
        if control.selected().get(segment) == Some(&false) {
            control.set_selected(cx, &[segment]);
        }
    });
}

pub(super) fn set_label(tree: &mut UiTree, label: WidgetId, text: impl Into<String>) {
    tree.update::<Label, _>(label, |label, cx| label.set_text(cx, text));
}

pub(super) fn gap(points: f32) -> LayoutSize<noa_gpui_core::style::LengthPercentage> {
    LayoutSize {
        width: length(space(points)),
        height: length(space(points)),
    }
}

pub(super) fn group() -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Column,
        gap: gap(8.0),
        flex_shrink: 0.0,
        size: LayoutSize {
            width: percent(1.0),
            height: auto(),
        },
        ..Style::default()
    })
}

pub(super) fn actions() -> Container {
    Container::wrapping_row(space(8.0), space(8.0)).align_items(AlignItems::CENTER)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::Mutex;

    use noa_gpui_core::{Event, Key};
    use noa_gpui_platform::Screen;
    use noa_gpui_scene::Size;
    use web_preview::error::Error;
    use web_preview::link::{HostLink, LinkEvent};
    use web_preview::model::{
        Annotation, CssRect, ElementInfo, FrozenFrame, Load, Phase, SessionView, Viewport,
    };
    use web_preview::proposal::{Change, Comparison, Difference, Trial};
    use web_preview::review::After;
    use web_preview::review::{Decision, Review, Said, Speaker};
    use web_preview::wire::Reply;

    use super::*;
    use crate::ui::panel::Asked;
    use crate::ui::{FEEDBACK_TAB, WebPreview};

    #[derive(Default)]
    struct Letters {
        started: usize,
        listed: Vec<PathBuf>,
        sent: Vec<(u64, String)>,
        events: Vec<CourierEvent>,
    }

    struct FakePost(Rc<RefCell<Letters>>);

    impl Post for FakePost {
        fn list(&self, identity: &Path) {
            self.0.borrow_mut().listed.push(identity.to_owned());
        }

        fn send(&self, pane: &AgentPane, text: String) {
            self.0.borrow_mut().sent.push((pane.id, text));
        }

        fn poll(&self) -> Vec<CourierEvent> {
            std::mem::take(&mut self.0.borrow_mut().events)
        }
    }

    struct Bench {
        tree: UiTree,
        text: TextStore,
        panel: FeedbackPanel,
        state: UiState,
        letters: Rc<RefCell<Letters>>,
        woken: Arc<Mutex<usize>>,
    }

    fn view() -> SessionView {
        SessionView {
            appearance: Default::default(),
            now: None,
            load_since: None,
            connection: Default::default(),
            revision: 1,
            identity: "/repo".into(),
            phase: Phase::Ready,
            browser: None,
            url: "http://localhost:3000/".into(),
            title: String::new(),
            load: Load::Loaded,
            can_go_back: false,
            can_go_forward: false,
            viewport: Viewport::DESKTOP,
            frozen: None,
            console_seq: 0,
            network_seq: 0,
            feedback_revision: 1,
            live: 1,
            target: 1,
            file_chooser: None,
            recording: None,
            tab: 0,
            turn: 0,
            tabs: Vec::new(),
            agent_waits: None,
            steps: None,
            trial: None,
        }
    }

    fn annotation(id: u64, frame: u64, comment: &str) -> Annotation {
        let rect = CssRect {
            x: 0.0,
            y: 0.0,
            width: 30.0,
            height: 20.0,
        };
        let mark = if id == 1 {
            Mark::Element(Box::new(ElementInfo {
                selector: "#buy".into(),
                tag: "button".into(),
                text: String::new(),
                html: String::new(),
                rect,
                styles: Vec::new(),
            }))
        } else {
            Mark::Region(rect)
        };
        Annotation {
            id,
            frame,
            mark,
            comment: comment.into(),
            review: Default::default(),
        }
    }

    fn feedback() -> Feedback {
        let frame = |id| FrozenFrame {
            appearance: Default::default(),
            id,
            url: String::new(),
            title: String::new(),
            viewport: Viewport::DESKTOP,
            css_width: 1280.0,
            css_height: 800.0,
            path: PathBuf::new(),
            scroll: None,
            trail: None,
        };
        Feedback {
            revision: 1,
            frames: vec![frame(70), frame(80)],
            annotations: vec![
                annotation(1, 70, "高さを直す"),
                annotation(2, 80, "余白"),
                annotation(3, 70, "色"),
            ],
        }
    }

    fn draft(text: &str) -> Option<Result<PromptDraft>> {
        Some(Ok(PromptDraft {
            revision: 1,
            text: text.into(),
            screenshots: Vec::new(),
            shortened: false,
        }))
    }

    fn pane(id: u64, refusal: Option<&str>) -> AgentPane {
        AgentPane {
            id,
            instance: "first".into(),
            kind: "claude".into(),
            name: "担当".into(),
            cwd: "/other".into(),
            here: id == 1,
            refusal: refusal.map(str::to_owned),
        }
    }

    impl Bench {
        fn new() -> Self {
            let mut tree = UiTree::new();
            let window = tree.insert(
                None,
                Container::new(Style {
                    flex_direction: FlexDirection::Column,
                    size: LayoutSize {
                        width: percent(1.0),
                        height: percent(1.0),
                    },
                    ..Style::default()
                }),
            );
            let woken = Arc::new(Mutex::new(0));
            let wakes = woken.clone();
            let state = UiState {
                far_host: None,
                carried: None,
                view: Some(view()),
                lost: None,
                mode: Mode::Annotate,
                demo: false,
                can_show_pages: true,
                console: Vec::new(),
                network: Vec::new(),
                element: None,
                steps: Default::default(),
                feedback: feedback(),
                prompt: draft("本文"),
                selected: None,
                still: None,
                body: None,
                connecting: None,
                appearing: None,
                wish: None,
                resized: Asked::Never,
                added: Asked::Never,
                inspected: Asked::Never,
                frozen: Asked::Never,
                opened: Asked::Never,
                wake: Arc::new(move || *wakes.lock().unwrap() += 1),
            };
            let letters = Rc::new(RefCell::new(Letters::default()));
            let post = letters.clone();
            let start: StartPost = Box::new(move |_| {
                post.borrow_mut().started += 1;
                Box::new(FakePost(post.clone()))
            });
            let panel = FeedbackPanel::with_post(&mut tree, window, &state, start);
            let mut bench = Self {
                tree,
                text: TextStore::new(Default::default()),
                panel,
                state,
                letters,
                woken,
            };
            bench.sync();
            bench
        }

        fn sync(&mut self) {
            self.panel.sync(&mut self.tree, &mut self.text, &self.state);
            self.tree.prepare(Size::new(400.0, 1_600.0), &mut self.text);
        }

        fn input(&mut self, to: WidgetId, event: Event) -> Vec<Action> {
            self.tree.set_focus(Some(to));
            self.tree.dispatch(event, &mut self.text);
            let mut actions = Vec::new();
            for message in self.tree.take_messages() {
                actions.extend(self.panel.handle(&message, &mut self.tree, &self.state));
            }
            self.sync();
            actions
        }

        fn press(&mut self, button: WidgetId) -> Vec<Action> {
            let space = Event::KeyDown {
                key: Key::Space,
                modifiers: Default::default(),
            };
            self.input(button, space)
        }

        fn receive(&mut self, event: CourierEvent) -> Vec<Action> {
            self.letters.borrow_mut().events.push(event);
            self.wake()
        }

        fn wake(&mut self) -> Vec<Action> {
            let actions = self.panel.woken(&mut self.tree, &self.state);
            self.sync();
            actions
        }

        fn choose(&mut self, panes: Vec<AgentPane>, row: usize) {
            self.press(self.panel.delivery.menu);
            self.receive(CourierEvent::Panes(Ok(panes)));
            let (row, _) = self.panel.delivery.rows[row];
            self.press(row);
        }

        fn label(&self, id: WidgetId) -> &str {
            self.tree.get::<Label>(id).unwrap().text()
        }

        fn select(&mut self, id: u64) {
            self.state.selected = Some(id);
            self.sync();
        }
    }

    #[test]
    fn the_list_numbers_annotations_as_the_pictures_do_and_follows_the_selection() {
        let mut bench = Bench::new();
        let table = bench.panel.notes.table;
        let numbers: Vec<&str> = bench
            .panel
            .notes
            .rows
            .iter()
            .map(|row| row.number.as_str())
            .collect();
        assert_eq!(numbers, ["1-1", "2-1", "1-2"]);
        assert_eq!(bench.panel.notes.rows[1].target, "範囲 30×20");
        assert!(bench.tree.is_hidden(bench.panel.notes.editor.section));

        bench.select(3);
        let selected = |bench: &Bench| bench.tree.get::<TableView>(table).unwrap().selected_rows();
        assert_eq!(selected(&bench), [2]);
        let up = Event::KeyDown {
            key: Key::ArrowUp,
            modifiers: Default::default(),
        };
        assert_eq!(bench.input(table, up), [Action::Select(Some(2))]);

        bench.state.feedback = Feedback {
            revision: 2,
            ..Feedback::default()
        };
        bench.sync();
        assert!(bench.tree.is_hidden(table));
        assert_eq!(bench.label(bench.panel.notes.summary), HOW_TO_MARK_NOW);
    }

    #[test]
    fn a_comment_is_saved_only_after_a_change_and_kept_until_it_is_listed() {
        let mut bench = Bench::new();
        bench.select(1);
        let (area, save) = (bench.panel.notes.editor.area, bench.panel.notes.editor.save);
        assert_eq!(bench.press(save), []);
        assert_eq!(bench.input(area, Event::Text("。".into())), []);

        bench.select(2);
        assert_eq!(bench.tree.get::<TextArea>(area).unwrap().text(), "余白");
        bench.select(1);
        let edited = "高さを直す。";
        assert_eq!(bench.tree.get::<TextArea>(area).unwrap().text(), edited);
        let edit = Action::Request(Request::FeedbackEdit {
            id: 1,
            comment: edited.into(),
        });
        assert_eq!(bench.press(save), [edit.clone()]);
        assert_eq!(
            bench.press(save),
            [edit],
            "a refused edit can be sent again"
        );

        bench.state.feedback.annotations[0].comment = edited.into();
        bench.sync();
        assert!(bench.panel.notes.editor.drafts.is_empty());
        assert_eq!(bench.press(save), []);
    }

    #[test]
    fn a_comment_over_its_limit_is_not_saved() {
        let mut bench = Bench::new();
        bench.select(1);
        let editor = &bench.panel.notes.editor;
        let (area, save, length) = (editor.area, editor.save, editor.length);
        bench.input(area, Event::Text("字".repeat(MAX_COMMENT_CHARS)));
        assert_eq!(bench.press(save), []);
        assert!(bench.label(length).contains("5 文字超えています"));
    }

    #[test]
    fn an_annotation_is_deleted_by_a_second_press_on_the_same_one() {
        let mut bench = Bench::new();
        bench.select(1);
        let delete = bench.panel.notes.editor.delete;
        assert_eq!(bench.press(delete), []);
        bench.select(2);
        assert_eq!(bench.press(delete), [], "the first press was for another");
        assert_eq!(
            bench.press(delete),
            [Action::Request(Request::FeedbackDelete { id: 2 })]
        );
    }

    #[test]
    fn without_a_prompt_send_and_copy_do_nothing() {
        for prompt in [
            None,
            Some(Err(Error::new(ErrorCode::TooLarge, "9 バイト超えています"))),
            draft(" \n"),
        ] {
            let mut bench = Bench::new();
            bench.choose(vec![pane(1, None)], 0);
            bench.state.prompt = prompt.clone();
            bench.sync();
            let (send, copy) = (bench.panel.delivery.send, bench.panel.delivery.copy);
            assert_eq!(bench.press(send), []);
            assert_eq!(bench.press(copy), []);
            for button in [send, copy] {
                assert!(!bench.tree.is_enabled(button));
                let message = click(&mut bench, button);
                let actions = bench.panel.handle(&message, &mut bench.tree, &bench.state);
                assert_eq!(actions, []);
            }
            assert!(bench.letters.borrow().sent.is_empty());
            if let Some(Err(error)) = prompt {
                assert_eq!(bench.label(bench.panel.prompt.reason), error.message);
            }
        }
    }

    fn click(bench: &mut Bench, button: WidgetId) -> Message {
        bench.tree.set_enabled(button, true);
        bench.tree.set_focus(Some(button));
        let space = Event::KeyDown {
            key: Key::Space,
            modifiers: Default::default(),
        };
        bench.tree.dispatch(space, &mut bench.text);
        bench.tree.take_messages().pop().unwrap()
    }

    #[test]
    fn the_edited_prompt_is_what_is_sent_and_copied() {
        let mut bench = Bench::new();
        bench.choose(vec![pane(1, None)], 0);
        bench.input(bench.panel.prompt.view, Event::Text("先に".into()));
        bench.sync();
        assert_eq!(
            bench.press(bench.panel.delivery.copy),
            [Action::Copy("先に本文".into())]
        );
        assert!(bench.letters.borrow().sent.is_empty());
        bench.press(bench.panel.delivery.send);
        assert_eq!(bench.letters.borrow().sent, [(1, "先に本文".to_owned())]);

        bench.state.prompt = draft("新しい本文");
        bench.sync();
        assert_eq!(bench.panel.prompt.text(&bench.tree), "新しい本文");
    }

    #[test]
    fn an_edit_survives_a_prompt_that_only_names_new_pictures() {
        let mut bench = Bench::new();
        let with_picture = |path: &str, text: &str| {
            Some(Ok(PromptDraft {
                revision: 1,
                text: format!("{text}\n画像: {path}"),
                screenshots: vec![path.into()],
                shortened: false,
            }))
        };
        bench.state.prompt = with_picture("/s/1-2.png", "本文");
        bench.sync();
        bench.input(bench.panel.prompt.view, Event::Text("先に".into()));
        bench.state.prompt = None;
        bench.sync();
        assert_eq!(bench.panel.prompt.text(&bench.tree), "");
        bench.state.prompt = with_picture("/s/1-3.png", "本文");
        bench.sync();
        let text = bench.panel.prompt.text(&bench.tree);
        assert_eq!(text, "先に本文\n画像: /s/1-3.png");

        bench.state.prompt = with_picture("/s/1-4.png", "別の本文");
        bench.sync();
        let text = bench.panel.prompt.text(&bench.tree);
        assert_eq!(text, "別の本文\n画像: /s/1-4.png");
    }

    fn put(bench: &mut Bench, id: u64, progress: Progress, talk: &[(Speaker, &str)]) {
        let annotation = &mut bench.state.feedback.annotations[id as usize - 1];
        annotation.review.changed += 1;
        annotation.review.progress = progress;
        annotation.review.talk = talk
            .iter()
            .map(|(by, text)| Said {
                by: *by,
                text: (*text).into(),
            })
            .collect();
    }

    fn agent_waits(bench: &mut Bench, waits: Option<bool>) {
        bench.state.view.as_mut().unwrap().agent_waits = waits;
        bench.sync();
    }

    #[test]
    fn a_waiting_agent_is_handed_exactly_the_annotations_on_show() {
        let mut bench = Bench::new();
        let hand = bench.panel.notes.handing.hand();
        assert!(bench.tree.is_hidden(hand), "the service is too old");
        agent_waits(&mut bench, Some(false));
        assert!(bench.tree.is_hidden(hand), "nothing was ever handed over");
        put(&mut bench, 2, Progress::Accepted, &[]);
        agent_waits(&mut bench, Some(true));
        assert!(!bench.tree.is_hidden(hand));
        let seen = [0, 2].map(|at: usize| bench.state.feedback.annotations[at].seen());
        assert_eq!(
            bench.press(hand),
            [
                Action::Request(Request::FeedbackHand { seen: seen.into() }),
                Action::SetMode(Mode::Browse),
            ]
        );
        for id in [1, 3] {
            put(&mut bench, id, Progress::Handed, &[]);
        }
        bench.sync();
        assert!(bench.tree.is_hidden(hand), "it cannot be handed over twice");
    }

    #[test]
    fn an_unsaved_comment_keeps_the_annotations_from_being_handed_over() {
        let mut bench = Bench::new();
        agent_waits(&mut bench, Some(true));
        bench.select(1);
        let hand = bench.panel.notes.handing.hand();
        assert!(bench.tree.is_enabled(hand));
        bench.input(bench.panel.notes.editor.area, Event::Text("追記".into()));
        assert!(!bench.tree.is_enabled(hand));
    }

    #[test]
    fn a_report_is_accepted_or_sent_back_with_words() {
        let mut bench = Bench::new();
        agent_waits(&mut bench, Some(false));
        bench.select(1);
        let [section, words, accept, send] = bench.panel.notes.conversation.widgets();
        assert!(bench.tree.is_hidden(section));
        put(
            &mut bench,
            1,
            Progress::Reported,
            &[(Speaker::Agent, "直した")],
        );
        bench.sync();
        assert!(!bench.tree.is_hidden(section));
        assert!(!bench.tree.is_enabled(send));
        let seen = bench.state.feedback.annotations[0].seen();
        assert_eq!(
            bench.press(accept),
            [Action::Request(Request::FeedbackAccept { seen })]
        );

        bench.input(words, Event::Text("まだ低い".into()));
        assert!(bench.tree.is_enabled(send));
        let reply = Request::FeedbackReply {
            id: 1,
            text: "まだ低い".into(),
        };
        assert_eq!(bench.press(send), [Action::Request(reply)]);
        assert_eq!(
            bench.tree.get::<TextArea>(words).unwrap().text(),
            "まだ低い"
        );
        let talk = [(Speaker::Agent, "直した"), (Speaker::Person, "まだ低い")];
        put(&mut bench, 1, Progress::Handed, &talk);
        bench.sync();
        assert_eq!(bench.tree.get::<TextArea>(words).unwrap().text(), "");
        assert!(bench.tree.is_hidden(accept));
    }

    fn raise(bench: &mut Bench, id: u64) {
        agent_waits(bench, Some(false));
        bench.state.feedback.annotations[id as usize - 1].review = Review::raised();
        bench.state.mode = Mode::Browse;
        bench.select(id);
    }

    #[test]
    fn the_person_decides_on_what_an_agent_raised_with_or_without_words() {
        for (at, decision, told) in [
            (0, Decision::Fix, "直してください"),
            (1, Decision::Keep, "このままでよいです"),
        ] {
            let mut bench = Bench::new();
            raise(&mut bench, 1);
            let conversation = &bench.panel.notes.conversation;
            let buttons = conversation.decisions();
            let [section, words, accept, send] = conversation.widgets();
            let editor = &bench.panel.notes.editor;
            let (area, save) = (editor.area, editor.save);
            assert!(!bench.tree.is_hidden(section) && bench.tree.is_hidden(accept));
            assert!(bench.tree.is_hidden(area) && bench.tree.is_hidden(save));
            assert!(!bench.tree.is_enabled(send));
            let seen = bench.state.feedback.annotations[0].seen();
            let decide = |words: &str| {
                let words = words.to_owned();
                let request = Request::FeedbackDecide {
                    seen,
                    decision,
                    words,
                };
                [Action::Request(request), Action::Show(None)]
            };
            assert_eq!(bench.press(buttons[at]), decide(""));
            bench.input(words, Event::Text("余白だけ".into()));
            assert!(bench.tree.is_enabled(send), "words alone answer as well");
            assert_eq!(bench.press(buttons[at]), decide("余白だけ"));

            let text = format!("{told}\n余白だけ");
            put(
                &mut bench,
                1,
                Progress::Accepted,
                &[(Speaker::Person, &text)],
            );
            bench.state.feedback.annotations[0].review.decision = Some(decision);
            bench.sync();
            assert_eq!(bench.tree.get::<TextArea>(words).unwrap().text(), "");
            assert!(buttons.map(|b| bench.tree.is_hidden(b)) == [true; 2]);
        }
    }

    #[test]
    fn a_decision_is_not_taken_with_words_that_are_too_long() {
        let mut bench = Bench::new();
        raise(&mut bench, 1);
        let conversation = &bench.panel.notes.conversation;
        let buttons = conversation.decisions();
        let [_, words, ..] = conversation.widgets();
        let long = "あ".repeat(MAX_COMMENT_CHARS + 1);
        bench.input(words, Event::Text(long));
        for button in buttons {
            assert!(!bench.tree.is_enabled(button));
        }
        bench.select(2);
        for button in buttons {
            assert!(bench.tree.is_hidden(button), "2 is of the person");
        }
    }

    fn offer(bench: &mut Bench, id: u64) {
        put(bench, id, Progress::Asked, &[(Speaker::Agent, "どちら")]);
        let written = r##"[{"name": "赤く", "css": "#a { color: red }"},
            {"name": "広く", "css": "#a { gap: var(--g) }", "adjust": [
              {"property": "--g", "label": "間隔", "min": 0, "max": 8, "step": 2, "value": 4}]}]"##;
        let proposals = web_preview::proposal::read(written).unwrap();
        bench.state.feedback.annotations[id as usize - 1]
            .review
            .proposals = proposals;
        bench.sync();
    }

    fn trial(option: usize, values: &[f64]) -> Trial {
        Trial {
            annotation: 1,
            option,
            values: values.into(),
        }
    }

    fn arrow(bench: &mut Bench, to: WidgetId, key: Key) -> Vec<Action> {
        let modifiers = Default::default();
        bench.input(to, Event::KeyDown { key, modifiers })
    }

    fn pick_with(bench: &mut Bench, options: WidgetId, arrow_key: Key) -> Vec<Action> {
        assert_eq!(arrow(bench, options, arrow_key), []);
        bench.press(options)
    }

    #[test]
    fn a_proposal_is_tried_tuned_and_chosen_with_the_keyboard_alone() {
        let mut bench = Bench::new();
        agent_waits(&mut bench, Some(false));
        bench.state.mode = Mode::Browse;
        bench.select(1);
        let ways = |bench: &Bench| bench.panel.notes.conversation.ways().buttons();
        let [choose, keep] = ways(&bench);
        assert!(
            bench
                .tree
                .is_hidden(bench.panel.notes.conversation.ways().section())
        );
        offer(&mut bench, 1);
        assert!(
            !bench
                .tree
                .is_hidden(bench.panel.notes.conversation.ways().section())
        );
        assert!(bench.tree.is_hidden(choose) && !bench.tree.is_hidden(keep));

        let options = bench.panel.notes.conversation.ways().options();
        let first = [Action::Show(None), Action::Try(Some(trial(1, &[])))];
        assert_eq!(pick_with(&mut bench, options, Key::ArrowRight), first);
        bench.state.wish = Some(Some(trial(1, &[])));
        bench.sync();
        assert!(bench.panel.notes.conversation.ways().sliders().is_empty());
        assert!(!bench.tree.is_hidden(choose) && bench.tree.is_hidden(keep));
        let second = Action::Try(Some(trial(2, &[4.0])));
        assert_eq!(
            pick_with(&mut bench, options, Key::ArrowRight).last(),
            Some(&second)
        );

        bench.state.wish = Some(Some(trial(2, &[4.0])));
        bench.sync();
        let slider = bench.panel.notes.conversation.ways().sliders()[0];
        let wider = Action::Try(Some(trial(2, &[6.0])));
        assert_eq!(
            arrow(&mut bench, slider, Key::ArrowRight).last(),
            Some(&wider)
        );

        assert_eq!(pick_with(&mut bench, options, Key::ArrowLeft), first);
        bench.state.wish = Some(Some(trial(1, &[])));
        bench.sync();
        let again = Action::Try(Some(trial(2, &[6.0])));
        let went_on = pick_with(&mut bench, options, Key::ArrowRight);
        assert_eq!(went_on.last(), Some(&again), "what was tuned is kept");

        bench.state.wish = Some(Some(trial(2, &[6.0])));
        bench.sync();
        let [_, words, ..] = bench.panel.notes.conversation.widgets();
        bench.input(words, Event::Text("これで".into()));
        let seen = bench.state.feedback.annotations[0].seen();
        let chosen = Request::FeedbackChoose {
            seen,
            option: Some(2),
            values: vec![6.0],
            words: "これで".into(),
        };
        assert_eq!(bench.press(choose), [Action::Request(chosen)]);
        bench.input(words, Event::Text("長".repeat(MAX_COMMENT_CHARS)));
        assert!(!bench.tree.is_enabled(choose));
    }

    #[test]
    fn a_page_that_is_kept_is_an_answer_and_a_frozen_one_takes_none() {
        let mut bench = Bench::new();
        agent_waits(&mut bench, Some(false));
        offer(&mut bench, 1);
        bench.select(1);
        let [_, keep] = bench.panel.notes.conversation.ways().buttons();
        assert!(bench.state.mode == Mode::Annotate && !bench.tree.is_enabled(keep));
        bench.state.mode = Mode::Browse;
        bench.sync();
        let kept = Request::FeedbackChoose {
            seen: bench.state.feedback.annotations[0].seen(),
            option: None,
            values: Vec::new(),
            words: String::new(),
        };
        assert_eq!(bench.press(keep), [Action::Request(kept)]);
    }

    #[test]
    fn a_report_tells_in_what_it_differs_from_the_choice() {
        let mut bench = Bench::new();
        agent_waits(&mut bench, Some(false));
        bench.state.mode = Mode::Browse;
        put(
            &mut bench,
            1,
            Progress::Reported,
            &[(Speaker::Agent, "した")],
        );
        let differing = |count: usize| {
            let difference = |number| Difference {
                change: Change {
                    selector: format!("#e{number}"),
                    pseudo: None,
                    property: "width".into(),
                    was: "1px".into(),
                    then: "2px".into(),
                },
                now: Some("3px".into()),
            };
            Some(Comparison {
                same: 7,
                differing: (1..=count).map(difference).collect(),
            })
        };
        let frame = bench.state.feedback.frames[0].clone();
        for (comparison, told, untold) in [
            (None, "修正後", "選んだ案"),
            (differing(0), "選んだ案のとおりです（7 項目が一致）", "違い"),
            (differing(1), "#e1 の width: 案 2px、今 3px", "ほか"),
            (differing(5), "ほか 2 項目", "#e4"),
        ] {
            let after = After {
                frame: frame.clone(),
                errors: 0,
                failed_requests: 0,
                comparison,
            };
            bench.state.feedback.annotations[0].review.after = Some(after);
            bench.select(1);
            let shown = bench.label(bench.panel.notes.conversation.evidence());
            assert!(shown.contains(told) && !shown.contains(untold), "{shown}");
        }
    }

    #[test]
    fn a_reply_under_way_stays_with_its_annotation() {
        let mut bench = Bench::new();
        agent_waits(&mut bench, Some(false));
        for id in [1, 2] {
            put(
                &mut bench,
                id,
                Progress::Asked,
                &[(Speaker::Agent, "どちら")],
            );
        }
        bench.select(1);
        let [_, words, ..] = bench.panel.notes.conversation.widgets();
        bench.input(words, Event::Text("左".into()));
        bench.select(2);
        assert_eq!(bench.tree.get::<TextArea>(words).unwrap().text(), "");
        bench.select(1);
        assert_eq!(bench.tree.get::<TextArea>(words).unwrap().text(), "左");
    }

    #[test]
    fn what_was_pasted_into_a_pane_counts_as_handed_over() {
        let mut bench = Bench::new();
        agent_waits(&mut bench, Some(false));
        bench.choose(vec![pane(1, None)], 0);
        bench.press(bench.panel.delivery.send);
        let annotations = bench.state.feedback.annotations.iter();
        let seen: Vec<_> = annotations.map(Annotation::seen).collect();
        let actions = bench.receive(CourierEvent::Sent {
            pane: 1,
            result: Ok(()),
        });
        let handed = Action::Request(Request::FeedbackHand { seen });
        assert_eq!(actions.last(), Some(&handed));
        assert_eq!(actions.len(), 2);
    }

    #[test]
    fn an_edit_over_the_limit_disables_only_sending() {
        let mut bench = Bench::new();
        bench.state.prompt = draft(&"a".repeat(MAX_PROMPT_BYTES));
        bench.sync();
        bench.choose(vec![pane(1, None)], 0);
        let (send, copy) = (bench.panel.delivery.send, bench.panel.delivery.copy);
        assert!(bench.tree.is_enabled(send));
        bench.input(bench.panel.prompt.view, Event::Text("字".into()));
        assert!(!bench.tree.is_enabled(send));
        assert!(bench.tree.is_enabled(copy));
        assert!(
            bench
                .label(bench.panel.prompt.about)
                .contains("3 バイト超えている")
        );
        bench.press(send);
        assert!(bench.letters.borrow().sent.is_empty());
    }

    #[test]
    fn the_courier_starts_when_the_pane_menu_opens_first() {
        let mut bench = Bench::new();
        bench.wake();
        bench.press(bench.panel.delivery.copy);
        assert_eq!(bench.letters.borrow().started, 0);
        let menu = bench.panel.delivery.menu;
        for _ in 0..3 {
            bench.press(menu);
        }
        let letters = bench.letters.borrow();
        assert_eq!(letters.started, 1);
        assert_eq!(letters.listed, [PathBuf::from("/repo"), "/repo".into()]);
        assert!(letters.sent.is_empty());
    }

    #[test]
    fn a_demo_starts_no_courier_and_asks_for_no_prompt() {
        let mut bench = Bench::new();
        bench.state.demo = true;
        bench.state.prompt = None;
        bench.panel.placed(&bench.tree);
        assert_eq!(bench.wake(), []);
        assert_eq!(
            bench.press(bench.panel.delivery.menu),
            [Action::Notice(NO_PANES_IN_A_DEMO.into())]
        );
        assert_eq!(bench.letters.borrow().started, 0);
    }

    #[test]
    fn a_pane_that_cannot_take_a_prompt_says_why_and_is_not_chosen() {
        let mut bench = Bench::new();
        bench.press(bench.panel.delivery.menu);
        let panes = vec![pane(1, None), pane(2, Some("作業中です"))];
        bench.receive(CourierEvent::Panes(Ok(panes)));
        let (row, _) = bench.panel.delivery.rows[1];
        assert!(!bench.tree.is_enabled(row));
        let message = click(&mut bench, row);
        bench.panel.handle(&message, &mut bench.tree, &bench.state);
        assert_eq!(bench.panel.delivery.chosen, None);
        let words = bench.tree.children(row)[1];
        assert_eq!(bench.label(words), "/other · 選べません: 作業中です");
        assert!(!bench.tree.is_enabled(bench.panel.delivery.send));

        let (row, _) = bench.panel.delivery.rows[0];
        bench.press(row);
        assert_eq!(bench.panel.delivery.chosen, Some(pane(1, None)));
        assert!(bench.tree.is_hidden(bench.panel.delivery.panes));
        assert!(bench.tree.is_enabled(bench.panel.delivery.send));
    }

    #[test]
    fn a_window_of_another_mac_looks_for_no_pane_and_says_why() {
        let mut bench = Bench::new();
        bench.state.far_host = Some(FarHost::reached_by("studio".into(), None));
        bench.sync();
        let hint = bench.panel.delivery.hint;
        assert!(!bench.tree.is_hidden(hint));
        assert_eq!(bench.label(hint), no_panes_of("studio"));
        let told = [Action::Notice(no_panes_of("studio"))];
        assert_eq!(bench.press(bench.panel.delivery.menu), told);
        assert_eq!(bench.letters.borrow().started, 0);
        assert!(!bench.tree.is_enabled(bench.panel.delivery.send));
        let copied = [Action::Copy("本文".into())];
        assert_eq!(bench.press(bench.panel.delivery.copy), copied);
    }

    #[test]
    fn a_chosen_pane_that_is_no_longer_listed_is_forgotten() {
        let mut bench = Bench::new();
        bench.choose(vec![pane(1, None)], 0);
        bench.press(bench.panel.delivery.menu);
        let restarted = AgentPane {
            instance: "second".into(),
            ..pane(1, None)
        };
        bench.receive(CourierEvent::Panes(Ok(vec![restarted])));
        assert_eq!(bench.panel.delivery.chosen, None);
        assert!(!bench.tree.is_enabled(bench.panel.delivery.send));
    }

    #[test]
    fn a_chosen_pane_that_turns_unusable_gets_nothing_until_it_is_usable_again() {
        for closed_while_waiting in [false, true] {
            let mut bench = Bench::new();
            bench.choose(vec![pane(1, None)], 0);
            let (menu, send) = (bench.panel.delivery.menu, bench.panel.delivery.send);
            bench.press(menu);
            if closed_while_waiting {
                bench.press(menu);
            }
            let busy = pane(1, Some("作業中です"));
            bench.receive(CourierEvent::Panes(Ok(vec![busy])));

            assert!(!bench.tree.is_enabled(send));
            let message = click(&mut bench, send);
            bench.panel.handle(&message, &mut bench.tree, &bench.state);
            bench.sync();
            assert!(bench.letters.borrow().sent.is_empty());
            let hint = bench.panel.delivery.hint;
            assert!(!bench.tree.is_hidden(hint));
            assert!(bench.label(hint).contains("作業中です"));

            bench.receive(CourierEvent::Panes(Ok(vec![pane(1, None)])));
            bench.press(send);
            assert_eq!(bench.letters.borrow().sent, [(1, "本文".to_owned())]);
        }
    }

    #[test]
    fn a_result_names_the_pane_it_is_about_when_another_is_chosen_meanwhile() {
        let refused = Error::new(ErrorCode::Conflict, "入力欄に下書きがあります");
        for (result, words) in [
            (Ok(()), "claude #1 担当: 送信しました"),
            (Err(refused), "claude #1 担当: 入力欄に下書きがあります"),
        ] {
            let mut bench = Bench::new();
            bench.choose(vec![pane(1, None), pane(2, None)], 0);
            bench.press(bench.panel.delivery.send);
            bench.choose(vec![pane(1, None), pane(2, None)], 1);
            assert_eq!(bench.panel.delivery.chosen, Some(pane(2, None)));
            let hint = bench.panel.delivery.hint;
            assert_eq!(bench.label(hint), "claude #1 担当へ送信しています…");

            let succeeded = result.is_ok();
            let actions = bench.receive(CourierEvent::Sent { pane: 1, result });
            assert_eq!(bench.label(bench.panel.delivery.outcome), words);
            let notice = Action::Notice("claude #1 担当へプロンプトを送信しました".into());
            assert_eq!(actions, Vec::from_iter(succeeded.then_some(notice)));
        }
    }

    #[test]
    fn a_pane_list_that_fails_disables_sending_and_leaves_copying() {
        for closed_while_waiting in [false, true] {
            let mut bench = Bench::new();
            bench.choose(vec![pane(1, None)], 0);
            let (menu, send, copy) = (
                bench.panel.delivery.menu,
                bench.panel.delivery.send,
                bench.panel.delivery.copy,
            );
            assert!(bench.tree.is_enabled(send));
            bench.press(menu);
            if closed_while_waiting {
                bench.press(menu);
            }
            let off = Error::new(ErrorCode::Unavailable, "Noa の設定でサーバーが無効です");
            bench.receive(CourierEvent::Panes(Err(off.clone())));

            assert!(!bench.tree.is_enabled(send));
            let message = click(&mut bench, send);
            bench.panel.handle(&message, &mut bench.tree, &bench.state);
            assert!(bench.letters.borrow().sent.is_empty());
            let panes = bench.panel.delivery.panes;
            assert!(!bench.tree.is_hidden(panes));
            assert_eq!(bench.label(bench.tree.children(panes)[0]), off.message);
            assert_eq!(bench.press(copy), [Action::Copy("本文".into())]);
        }
    }

    #[test]
    fn a_list_that_arrives_after_the_menu_closed_still_forgets_a_pane_that_is_gone() {
        let mut bench = Bench::new();
        bench.choose(vec![pane(1, None)], 0);
        bench.press(bench.panel.delivery.menu);
        bench.press(bench.panel.delivery.menu);
        bench.receive(CourierEvent::Panes(Ok(vec![pane(2, None)])));
        assert_eq!(bench.panel.delivery.chosen, None);
        assert!(bench.tree.is_hidden(bench.panel.delivery.panes));
        assert!(!bench.tree.is_enabled(bench.panel.delivery.send));
    }

    #[test]
    fn a_prompt_is_sent_once_until_its_result_arrives() {
        let mut bench = Bench::new();
        bench.choose(vec![pane(1, None)], 0);
        let (send, outcome) = (bench.panel.delivery.send, bench.panel.delivery.outcome);
        bench.press(send);
        bench.press(send);
        assert_eq!(bench.letters.borrow().sent.len(), 1);

        let refused = Error::new(ErrorCode::Conflict, "入力欄に下書きがあります");
        let actions = bench.receive(CourierEvent::Sent {
            pane: 1,
            result: Err(refused.clone()),
        });
        assert_eq!(actions, []);
        assert_eq!(
            bench.label(outcome),
            format!("claude #1 担当: {}", refused.message)
        );
        assert_eq!(bench.letters.borrow().sent.len(), 1, "nothing is repeated");

        bench.press(send);
        assert_eq!(bench.letters.borrow().sent.len(), 2);
        let actions = bench.receive(CourierEvent::Sent {
            pane: 1,
            result: Ok(()),
        });
        assert!(matches!(actions[..], [Action::Notice(_)]));
        assert_eq!(bench.label(outcome), "claude #1 担当: 送信しました");
    }

    #[test]
    fn the_prompt_is_asked_for_once_per_list_while_the_panel_is_on_screen() {
        const ASK: Action = Action::Request(Request::FeedbackPrompt);
        let mut bench = Bench::new();
        bench.state.prompt = None;
        assert_eq!(bench.wake(), [], "not on screen yet");
        bench.panel.placed(&bench.tree);
        bench.panel.placed(&bench.tree);
        assert_eq!(*bench.woken.lock().unwrap(), 1);
        assert_eq!(bench.wake(), [ASK]);
        assert_eq!(bench.wake(), []);

        bench.state.view.as_mut().unwrap().feedback_revision = 2;
        assert_eq!(bench.wake(), [], "the new list has not arrived");
        bench.state.feedback.revision = 2;
        assert_eq!(bench.wake(), [ASK]);
        bench.state.prompt = draft("本文");
        bench.state.feedback.revision = 3;
        assert_eq!(bench.wake(), [], "the prompt is newer than the list");
    }

    #[test]
    fn a_list_lost_while_the_panel_is_hidden_is_asked_about_again() {
        const ASK: Action = Action::Request(Request::FeedbackPrompt);
        type Loss = fn(&mut UiState);
        let losses: [Loss; 2] = [
            |state| state.lost = Some("切断".into()),
            |state| state.feedback.annotations.clear(),
        ];
        for lose in losses {
            let mut bench = Bench::new();
            bench.state.prompt = None;
            bench.panel.placed(&bench.tree);
            assert_eq!(bench.wake(), [ASK]);

            bench.panel.on_screen = false;
            lose(&mut bench.state);
            assert_eq!(bench.wake(), []);
            bench.state.lost = None;
            bench.state.feedback = feedback();
            assert_eq!(bench.wake(), [], "nothing is asked for while hidden");

            bench.panel.on_screen = true;
            assert_eq!(bench.wake(), [ASK]);
            assert_eq!(bench.wake(), []);
        }
    }

    #[derive(Default)]
    struct Host {
        requests: RefCell<Vec<Request>>,
        events: RefCell<Vec<LinkEvent>>,
    }

    struct HostedBy(Rc<Host>);

    impl HostLink for HostedBy {
        fn request(&self, request: Request) -> u64 {
            let mut requests = self.0.requests.borrow_mut();
            requests.push(request);
            requests.len() as u64
        }

        fn frame_taken(&self, _: u64) {}

        fn poll(&self) -> Vec<LinkEvent> {
            self.0.events.take()
        }

        fn reconnect(&self) {}
    }

    #[test]
    fn a_reconnect_behind_the_debug_tab_makes_the_prompt_again_once() {
        const DEBUG_TAB: usize = 0;
        for reconnected_at_once in [false, true] {
            let host = Rc::new(Host::default());
            let link = Box::new(HostedBy(host.clone()));
            let mut window = WebPreview::live(Path::new("/repo"), link, true, Arc::new(|| {}));
            let mut text = TextStore::new(Default::default());
            let wake = |window: &mut WebPreview, text: &mut TextStore, events: Vec<LinkEvent>| {
                host.events.borrow_mut().extend(events);
                window.woken(text);
            };
            let show = |window: &mut WebPreview, text: &mut TextStore, tab: usize| {
                window.show_tab(tab);
                window.prepare(Size::new(1280.0, 860.0), text);
            };
            let answer = |asked: Request, reply: Reply| {
                let requests = host.requests.borrow();
                let last = requests.iter().rposition(|request| *request == asked);
                LinkEvent::Reply {
                    id: last.unwrap() as u64 + 1,
                    result: Ok(reply),
                }
            };
            let prompts = || {
                let requests = host.requests.borrow();
                let asks = |request: &&Request| **request == Request::FeedbackPrompt;
                requests.iter().filter(asks).count()
            };
            let connected = || vec![LinkEvent::Connected, LinkEvent::Session(Box::new(view()))];
            let composed = || Reply::Prompt(draft("本文").unwrap().unwrap());
            let lost = LinkEvent::Lost {
                reason: "切断".into(),
            };

            show(&mut window, &mut text, FEEDBACK_TAB);
            wake(&mut window, &mut text, connected());
            let list = answer(Request::FeedbackList, Reply::Feedback(feedback()));
            wake(&mut window, &mut text, vec![list]);
            assert_eq!(prompts(), 1);
            let made = answer(Request::FeedbackPrompt, composed());
            wake(&mut window, &mut text, vec![made]);
            assert!(matches!(window.state.prompt, Some(Ok(_))));

            show(&mut window, &mut text, DEBUG_TAB);
            if reconnected_at_once {
                let mut events = vec![lost];
                events.extend(connected());
                wake(&mut window, &mut text, events);
            } else {
                wake(&mut window, &mut text, vec![lost]);
                wake(&mut window, &mut text, connected());
            }
            let list = answer(Request::FeedbackList, Reply::Feedback(feedback()));
            wake(&mut window, &mut text, vec![list]);
            assert_eq!(window.state.prompt, None);
            assert_eq!(prompts(), 1, "nothing is asked for while hidden");

            show(&mut window, &mut text, FEEDBACK_TAB);
            for _ in 0..3 {
                wake(&mut window, &mut text, Vec::new());
            }
            assert_eq!(prompts(), 2);
            let made = answer(Request::FeedbackPrompt, composed());
            wake(&mut window, &mut text, vec![made]);
            assert!(matches!(window.state.prompt, Some(Ok(_))));
        }
    }

    #[test]
    fn a_failed_prompt_can_be_asked_for_again() {
        let mut bench = Bench::new();
        let again = bench.panel.prompt.again;
        assert!(bench.tree.is_hidden(again));
        for (code, offered) in [(ErrorCode::Storage, true), (ErrorCode::TooLarge, false)] {
            bench.state.prompt = Some(Err(Error::new(code, "理由")));
            bench.sync();
            assert_eq!(!bench.tree.is_hidden(again), offered, "{code:?}");
        }
        bench.state.prompt = Some(Err(Error::new(ErrorCode::Storage, "理由")));
        bench.sync();
        assert_eq!(
            bench.press(again),
            [Action::Request(Request::FeedbackPrompt)]
        );
    }

    #[test]
    fn the_result_of_an_earlier_prompt_is_not_shown_beside_a_new_one() {
        let mut bench = Bench::new();
        bench.choose(vec![pane(1, None)], 0);
        bench.press(bench.panel.delivery.send);
        bench.receive(CourierEvent::Sent {
            pane: 1,
            result: Ok(()),
        });
        assert!(!bench.tree.is_hidden(bench.panel.delivery.outcome));
        bench.state.prompt = draft("別の本文");
        bench.sync();
        assert!(bench.tree.is_hidden(bench.panel.delivery.outcome));
    }
}
