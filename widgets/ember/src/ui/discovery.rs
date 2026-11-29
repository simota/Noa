//! Search only the selected scope. A history page is anchored to a message
//! identity so incoming replies do not shift the page a person is reading.

use ember::model::{Message, Run};
use noa_gpui_core::widgets::TextField;

use super::{Action, EmberScreen};

const PAGE_SIZE: usize = 60;

pub(super) fn matches(query: &str, fields: &[&str]) -> bool {
    if query.is_empty() {
        return true;
    }
    let haystacks: Vec<_> = fields.iter().map(|field| field.to_lowercase()).collect();
    query
        .split_whitespace()
        .all(|term| haystacks.iter().any(|field| field.contains(term)))
}

impl EmberScreen {
    pub(super) fn reset_discovery_scope(&mut self) {
        if self.discovery_scope == self.scope {
            return;
        }
        self.discovery_scope = self.scope.clone();
        self.history_query.clear();
        self.activity_query.clear();
        self.history_search_ids.clear();
        self.activity_search_ids.clear();
        self.history_anchor = None;
        self.history_scroll_reset = Some(true);
        self.reuse_pending = None;
        if let Some(pending) = &mut self.diff_pending {
            pending.invalidated = true;
        }
        self.set_field(self.ids.history_search, String::new());
        self.set_field(self.ids.activity_search, String::new());
        self.refresh_needed = true;
    }

    pub(super) fn history_matches(&self) -> Vec<&Message> {
        self.view
            .state
            .messages
            .iter()
            .filter(|message| {
                message.scope == self.scope
                    && (self.history_query.is_empty()
                        || self.history_search_ids.contains(&message.id))
            })
            .collect()
    }

    pub(super) fn history_range(&self, messages: &[&Message]) -> (usize, usize) {
        let end = self
            .history_anchor
            .as_ref()
            .and_then(|id| messages.iter().position(|message| message.id == *id))
            .map_or(messages.len(), |index| index + 1);
        (end.saturating_sub(PAGE_SIZE), end)
    }

    pub(super) fn activity_matches(&self, run: &Run) -> bool {
        self.activity_query.is_empty() || self.activity_search_ids.contains(&run.id)
    }

    /// Full text can fill the 32 MiB store. Search once per accepted query or
    /// service update; ordinary paint/resize only checks the matching IDs.
    pub(super) fn refresh_search_results(&mut self) {
        self.history_search_ids = if self.history_query.is_empty() {
            Default::default()
        } else {
            self.view
                .state
                .messages
                .iter()
                .filter(|message| {
                    message.scope == self.scope && matches(&self.history_query, &[&message.content])
                })
                .map(|message| message.id.clone())
                .collect()
        };
        self.activity_search_ids = if self.activity_query.is_empty() {
            Default::default()
        } else {
            self.view
                .state
                .runs
                .iter()
                .filter(|run| {
                    run.scope == self.scope
                        && matches(
                            &self.activity_query,
                            &[
                                &run.objective,
                                run.answer.as_deref().unwrap_or_default(),
                                run.error.as_deref().unwrap_or_default(),
                                run.artifact
                                    .as_ref()
                                    .map_or("", |artifact| artifact.title.as_str()),
                            ],
                        )
                })
                .map(|run| run.id.clone())
                .collect()
        };
    }

    pub(super) fn discover(&mut self, action: &Action) -> Result<(), String> {
        match action {
            Action::SearchHistory | Action::ClearHistorySearch => {
                if matches!(action, Action::ClearHistorySearch) {
                    self.set_field(self.ids.history_search, String::new());
                } else if self.field_composing(self.ids.history_search) {
                    return Err("検索する文字の変換を確定してください".into());
                }
                self.history_query = self.field(self.ids.history_search).trim().to_lowercase();
                self.history_anchor = None;
                self.history_scroll_reset = Some(self.history_query.is_empty());
                self.refresh_search_results();
            }
            Action::OlderHistory | Action::NewerHistory | Action::LatestHistory => {
                let messages = self.history_matches();
                let (start, end) = self.history_range(&messages);
                self.history_anchor = match action {
                    Action::OlderHistory if start > 0 => Some(messages[start - 1].id.clone()),
                    Action::OlderHistory => self.history_anchor.clone(),
                    Action::NewerHistory if end + PAGE_SIZE < messages.len() => {
                        Some(messages[end + PAGE_SIZE - 1].id.clone())
                    }
                    _ => None,
                };
                self.history_scroll_reset =
                    Some(matches!(action, Action::LatestHistory) && self.history_query.is_empty());
            }
            Action::SearchActivity | Action::ClearActivitySearch => {
                if matches!(action, Action::ClearActivitySearch) {
                    self.set_field(self.ids.activity_search, String::new());
                } else if self.field_composing(self.ids.activity_search) {
                    return Err("検索する文字の変換を確定してください".into());
                }
                self.activity_query = self.field(self.ids.activity_search).trim().to_lowercase();
                self.refresh_search_results();
            }
            _ => unreachable!(),
        }
        self.refresh_needed = true;
        Ok(())
    }

    pub(super) fn field_composing(&self, id: noa_gpui_core::WidgetId) -> bool {
        self.tree
            .get::<TextField>(id)
            .is_some_and(|field| !field.composition().is_empty())
    }
}
