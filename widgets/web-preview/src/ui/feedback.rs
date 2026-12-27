use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use noa_gpui_core::style::{
    AlignItems, FlexDirection, Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Container, ControlSize, Label, Pressable, RowSelectionChanged,
    ScrollView, SelectionMode, TableColumn, TableData, TableView, TextArea, TextChanged, TextView,
    Tone,
};
use noa_gpui_core::{Message, Style, UiTree, WidgetId};
use noa_gpui_text::TextStore;
use web_preview::error::{ErrorCode, Result};
use web_preview::feedback::send::{AgentPane, Courier, CourierEvent};
use web_preview::limits::{MAX_COMMENT_CHARS, MAX_PROMPT_BYTES};
use web_preview::model::{Annotation, Feedback, Mark, PromptDraft};
use web_preview::wire::Request;

use super::panel::{Action, Mode, Panel, UiState};
use crate::appearance::{font, space};
use crate::chrome::destructive;
use crate::chrome::emphasis::{Emphasis, button};
use crate::chrome::look::{Look, state_mark};
use crate::chrome::text::Text;

const ROW_HEIGHT: f32 = 28.0;
const HEADER_HEIGHT: f32 = 30.0;
const MOST_ROWS: usize = 6;
const PROMPT_HEIGHT: f32 = 200.0;

const HOW_TO_MARK: &str = "「注釈」を押すとページが止まります。要素をクリックするか、範囲をドラッグして注釈を付けてください";
const HOW_TO_MARK_NOW: &str =
    "止まったページの要素をクリックするか、範囲をドラッグして注釈を付けてください";
const DELETE: &str = "注釈を削除";
const CONFIRM_DELETE: &str = "もう一度押すと削除";
const COMPOSING: &str = "プロンプトを作っています…";
const NO_PANES_IN_A_DEMO: &str = "デモ表示では送信先のペインを調べません";

type Wake = Arc<dyn Fn() + Send + Sync>;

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

struct Noted {
    rows: Vec<[String; 3]>,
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
            [
                format!("{}-{}", screen + 1, frames[screen].1),
                target,
                comment.to_owned(),
            ]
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
        self.rows[row][column].as_str().into()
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
    rows: Vec<[String; 3]>,
    editor: Editor,
}

fn selected(state: &UiState) -> Option<&Annotation> {
    let id = state.selected?;
    state.feedback.annotations.iter().find(|a| a.id == id)
}

impl Notes {
    fn build(tree: &mut UiTree, parent: WidgetId) -> Self {
        let section = tree.insert(Some(parent), group());
        tree.insert(Some(section), Text::Heading.label("注釈"));
        let summary = tree.insert(Some(section), Text::Note.label("").wrap(true));
        let table = tree.insert(
            Some(section),
            TableView::new(
                vec![
                    TableColumn::new("番号", font(48.0)),
                    TableColumn::new("対象", font(104.0)),
                    TableColumn::new("コメント", font(120.0)).flex(1.0),
                ],
                Noted { rows: Vec::new() },
            )
            .selection_mode(SelectionMode::Single)
            .row_height(font(ROW_HEIGHT)),
        );
        tree.set_accessible_label(table, "注釈の一覧");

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

    fn sync(&mut self, tree: &mut UiTree, state: &UiState) {
        let annotations = &state.feedback.annotations;
        let count = annotations.len();
        let summary = match (count, state.mode) {
            (0, Mode::Browse) => HOW_TO_MARK.to_owned(),
            (0, Mode::Annotate) => HOW_TO_MARK_NOW.to_owned(),
            _ => format!("{count} 件。番号の後ろは画像の枠の番号です"),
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
    }

    fn sync_editor(&mut self, tree: &mut UiTree, state: &UiState, row: Option<usize>) {
        let editor = &mut self.editor;
        if state.feedback.revision > 0 {
            editor.drafts.retain(|id, draft| {
                let mut annotations = state.feedback.annotations.iter();
                annotations.any(|a| a.id == *id && a.comment != *draft)
            });
        }
        let annotation = selected(state);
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
        let [number, target, _] = &self.rows[row];
        set_label(tree, editor.title, format!("注釈 {number}: {target}"));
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
        tree.set_hidden(editor.length, state_of_comment.is_empty());
        set_label(tree, editor.length, state_of_comment);
        tree.set_enabled(editor.save, draft.is_some() && length <= MAX_COMMENT_CHARS);
        tree.update::<TextArea, _>(editor.area, |area, cx| area.set_text(cx, comment));
    }

    fn handle(&mut self, message: &Message, tree: &UiTree, state: &UiState) -> Vec<Action> {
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
        let Some(annotation) = selected(state) else {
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
            awaits_the_list: false,
            asked_for: None,
        }
    }

    fn sync(&mut self, tree: &mut UiTree, state: &UiState) {
        let draft = match &state.prompt {
            Some(Ok(draft)) => Some(draft),
            _ => None,
        };
        self.awaits_the_list =
            draft.is_none() && state.feedback.revision == 0 && self.is_edited(tree);
        if self.composed.as_ref() != draft && !self.awaits_the_list {
            self.composed = draft.cloned();
            let text = draft.map(|draft| draft.text.clone()).unwrap_or_default();
            tree.update::<TextView, _>(self.view, |view, cx| {
                view.set_text(cx, text);
                view.select(cx, 0..0);
            });
        }
        let reason = match &state.prompt {
            Some(Ok(_)) => None,
            _ if state.feedback.annotations.is_empty() => {
                Some("注釈を付けると、ここにプロンプトができます".to_owned())
            }
            Some(Err(error)) => Some(error.message.clone()),
            None if state.lost.is_some() => Some("接続が切れています".into()),
            None => Some(COMPOSING.into()),
        };
        let failed = matches!(&state.prompt, Some(Err(error)) if error.code != ErrorCode::TooLarge);
        tree.set_hidden(self.again, !failed || state.feedback.annotations.is_empty());
        tree.set_hidden(self.reason, reason.is_none());
        tree.set_hidden(self.view, reason.is_some());
        tree.set_hidden(self.about, reason.is_some());
        set_label(tree, self.reason, reason.unwrap_or_default());
        if let Some(draft) = &self.composed {
            let about = about_prompt(self.text(tree).len(), draft);
            set_label(tree, self.about, about);
        }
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

fn has_a_list(state: &UiState) -> bool {
    state.lost.is_none() && !state.feedback.annotations.is_empty()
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
    sending: Option<AgentPane>,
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

    fn sync(&mut self, tree: &mut UiTree, text: &mut TextStore, prompt: &Prompt) {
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
        let hint = if let Some(pane) = &self.sending {
            format!("{}へ送信しています…", title_of(pane))
        } else if let Some(refusal) = refusal {
            format!("送信できません: {refusal}。ペインの一覧を開くと調べ直します")
        } else if sendable && self.chosen.is_none() {
            "送信先のペインを選ぶと送信できます".into()
        } else {
            String::new()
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
            self.sending = Some(pane.clone());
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
                    let Some(sent) = self.sending.take_if(|sent| sent.id == pane) else {
                        continue;
                    };
                    let title = title_of(&sent);
                    if result.is_ok() {
                        actions.push(Action::Notice(format!("{title}へプロンプトを送信しました")));
                    }
                    self.result = Some(outcome(&title, &result));
                }
            }
        }
        actions
    }
}

fn outcome(title: &str, result: &Result<()>) -> Look {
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
    root: WidgetId,
    notes: Notes,
    prompt: Prompt,
    delivery: Delivery,
    on_screen: bool,
    wake: Wake,
}

impl FeedbackPanel {
    fn with_post(tree: &mut UiTree, parent: WidgetId, state: &UiState, start: StartPost) -> Self {
        let root = tree.insert(
            Some(parent),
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
                    left: length(space(4.0)),
                    right: length(space(4.0)),
                    top: length(space(4.0)),
                    bottom: length(space(4.0)),
                },
                ..Style::default()
            }),
        );
        Self {
            root,
            notes: Notes::build(tree, root),
            prompt: Prompt::build(tree, root),
            delivery: Delivery::build(tree, root, start),
            on_screen: false,
            wake: state.wake.clone(),
        }
    }
}

impl FeedbackPanel {
    pub fn has_an_edited_prompt(&self, tree: &UiTree) -> bool {
        self.prompt.is_edited(tree)
    }
}

impl Panel for FeedbackPanel {
    fn build(tree: &mut UiTree, parent: WidgetId, state: &UiState) -> Self {
        let start: StartPost = Box::new(|wake| Box::new(Courier::start(wake)));
        Self::with_post(tree, parent, state, start)
    }

    fn sync(&mut self, tree: &mut UiTree, text: &mut TextStore, state: &UiState) {
        self.notes.sync(tree, state);
        let composed_before = self.prompt.composed.clone();
        self.prompt.sync(tree, state);
        if self.prompt.composed.is_some() && self.prompt.composed != composed_before {
            self.delivery.result = None;
        }
        self.delivery.sync(tree, text, &self.prompt);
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
    }
}

fn pressed(message: &Message, button: WidgetId) -> bool {
    message.source == button && message.downcast_ref::<ButtonClicked>().is_some()
}

fn set_label(tree: &mut UiTree, label: WidgetId, text: impl Into<String>) {
    tree.update::<Label, _>(label, |label, cx| label.set_text(cx, text));
}

fn gap(points: f32) -> LayoutSize<noa_gpui_core::style::LengthPercentage> {
    LayoutSize {
        width: length(space(points)),
        height: length(space(points)),
    }
}

fn group() -> Container {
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

fn actions() -> Container {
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
        CssRect, ElementInfo, FrozenFrame, Load, Phase, SessionView, Viewport,
    };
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
            now: None,
            load_since: None,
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
        }
    }

    fn feedback() -> Feedback {
        let frame = |id| FrozenFrame {
            id,
            url: String::new(),
            title: String::new(),
            viewport: Viewport::DESKTOP,
            css_width: 1280.0,
            css_height: 800.0,
            path: PathBuf::new(),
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
                view: Some(view()),
                lost: None,
                mode: Mode::Annotate,
                demo: false,
                console: Vec::new(),
                network: Vec::new(),
                element: None,
                feedback: feedback(),
                prompt: draft("本文"),
                selected: None,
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
            .map(|[number, ..]| number.as_str())
            .collect();
        assert_eq!(numbers, ["1-1", "2-1", "1-2"]);
        assert_eq!(bench.panel.notes.rows[1][1], "範囲 30×20");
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
            let mut window = WebPreview::live(Path::new("/repo"), link, Arc::new(|| {}));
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
