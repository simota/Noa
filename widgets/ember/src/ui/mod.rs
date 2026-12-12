pub(crate) mod avatar;
mod discovery;
mod feed;
mod reuse;
mod runcard;
mod style;
mod thread;
mod views;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use ember::model::{
    AgentKind, Attachment, Command, MemoryEntry, RunKind, RunStatus, Scope, Settings, View,
};
use ember::reuse::{PreparedReuse, ReuseMode};
use noa_gpui_core::widgets::{
    ButtonClicked, CheckState, Checkbox, CheckboxChanged, Container, Label, PopUpButton,
    ScrollView, SelectionChanged, TextArea, TextField, TextView,
};
use noa_gpui_core::{Event, Key, Message, UiTree, WidgetId};
use noa_gpui_platform::Screen;
use noa_gpui_scene::Size;
use noa_gpui_text::TextStore;

use avatar::Avatar;
use feed::{Feed, Job, Update};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Conversation,
    Requests,
    Memory,
    Settings,
}

impl Page {
    const ALL: [Self; 4] = [
        Self::Conversation,
        Self::Requests,
        Self::Memory,
        Self::Settings,
    ];
    fn index(self) -> usize {
        match self {
            Self::Conversation => 0,
            Self::Requests => 1,
            Self::Memory => 2,
            Self::Settings => 3,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Conversation => "会話",
            Self::Requests => "アクティビティ",
            Self::Memory => "記憶",
            Self::Settings => "設定",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ActivityFilter {
    #[default]
    All,
    Active,
    Completed,
    NeedsAttention,
}

impl ActivityFilter {
    const ALL: [Self; 4] = [
        Self::All,
        Self::Active,
        Self::Completed,
        Self::NeedsAttention,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "すべて",
            Self::Active => "進行中",
            Self::Completed => "完了",
            Self::NeedsAttention => "要確認",
        }
    }

    fn matches(self, status: RunStatus) -> bool {
        match self {
            Self::All => true,
            Self::Active => !status.terminal(),
            Self::Completed => status == RunStatus::Completed,
            Self::NeedsAttention => matches!(status, RunStatus::Failed | RunStatus::Uncertain),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Suggestion {
    Conversation,
    Document,
    Research,
    /// 「変更を依頼」: a draft for a Change run (Git projects only).
    Change,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    Page(Page),
    FilterActivity(ActivityFilter),
    /// Opens the search row of the conversation or the activity page (⌘F).
    OpenSearch(Page),
    NewRequest,
    CloseRequestForm,
    SearchHistory,
    ClearHistorySearch,
    OlderHistory,
    NewerHistory,
    LatestHistory,
    SearchActivity,
    ClearActivitySearch,
    /// Clears the activity search and shows every run that needs the person
    /// (the cue that says a search hides some of them).
    ShowAttention,
    PrepareReuse(String, ReuseMode),
    ReviewReuse(Page),
    ClearReuse(Page),
    ChangePreview(String),
    Suggest(Suggestion),
    PickAgent(AgentKind),
    FocusRun(String),
    ResolveChange(String),
    Send,
    Start,
    StopConversation,
    Cancel(String),
    Attachments,
    PreviewFile,
    ClearAttachments,
    SharePreview,
    Artifact(String),
    ReadMessage(String),
    Remember(String),
    EditMemory(String),
    SaveMemory,
    NewMemory,
    DeleteMemory(String),
    SaveSettings,
    ApplyProject,
    Reconnect,
    RetryPending,
    Archive(String, bool),
    ShowArchived,
    DeleteRun(String),
    ClearConversation,
    PrepareHandoff(String),
    OpenHandoff,
    ClosePreview,
    Confirm,
    Export,
}

#[derive(Clone)]
enum Completion {
    Composer(String, Vec<String>),
    Objective(String, Vec<String>),
    Reused {
        page: Page,
        kind: RunKind,
        source: String,
        mode: ReuseMode,
        scope: Scope,
        objective: String,
        paths: Vec<String>,
    },
    Memory {
        id: Option<String>,
        scope: Scope,
        text: String,
    },
    Settings(Settings),
    Resolved,
    Other,
}

struct Pending {
    id: String,
    command: Command,
    completion: Completion,
    in_flight: bool,
}

struct PendingDiff {
    id: String,
    run_id: String,
    scope: Scope,
    page: Page,
    invalidated: bool,
}

struct PendingPreview {
    id: String,
    scope: Scope,
    page: Page,
    run_id: Option<String>,
    invalidated: bool,
}

enum Preview {
    Text,
    Attachment {
        attachment: Attachment,
        scope: Scope,
    },
    Handoff(PathBuf),
    /// A deletion waiting for its confirming press: the command that is sent
    /// and the name of what it deletes, both taken from the same target.
    Confirm(Command, String),
}

struct Ids {
    shell: WidgetId,
    navigation: WidgetId,
    navigation_buttons: [WidgetId; 4],
    pages: [WidgetId; 4],
    status: WidgetId,
    status_bar: crate::chrome::status::StatusBar,
    retry: WidgetId,
    scope: WidgetId,
    scope_label: WidgetId,
    history: WidgetId,
    history_scroll: WidgetId,
    history_search: WidgetId,
    history_search_row: WidgetId,
    history_search_toggle: WidgetId,
    history_summary: WidgetId,
    history_older: WidgetId,
    history_newer: WidgetId,
    history_latest: WidgetId,
    composer: WidgetId,
    send: WidgetId,
    stop: WidgetId,
    request_list: WidgetId,
    request_scroll: WidgetId,
    request_form: WidgetId,
    new_request: WidgetId,
    close_request: WidgetId,
    objective: WidgetId,
    activity_search: WidgetId,
    activity_search_row: WidgetId,
    activity_search_toggle: WidgetId,
    /// Says how many runs that need the person the activity search hides,
    /// with the one press that shows them.
    activity_hidden: WidgetId,
    activity_hidden_tag: WidgetId,
    activity_show_attention: WidgetId,
    reuse_panels: [WidgetId; 2],
    reuse_labels: [WidgetId; 2],
    kind: WidgetId,
    start: WidgetId,
    archive_toggle: WidgetId,
    activity_filters: [WidgetId; 4],
    activity_summary: WidgetId,
    memory_list: WidgetId,
    memory_scroll: WidgetId,
    memory_text: WidgetId,
    memory_scope: WidgetId,
    memory_scope_label: WidgetId,
    memory_save: WidgetId,
    agents: [WidgetId; 3],
    agent_notes: [WidgetId; 3],
    form_note: WidgetId,
    notifications: WidgetId,
    project_path: WidgetId,
    settings_save: WidgetId,
    backend_notice: WidgetId,
    share_panel: WidgetId,
    attachment_path: WidgetId,
    attachment_summary: WidgetId,
    preview_file: WidgetId,
    preview_page: WidgetId,
    preview_back: WidgetId,
    preview_title: WidgetId,
    preview_body: WidgetId,
    preview_note: WidgetId,
    preview_share: WidgetId,
    preview_open: WidgetId,
    preview_confirm: WidgetId,
    /// Every text editor with its own inline look.
    editors: Vec<(WidgetId, noa_gpui_core::StylePatch)>,
}

pub(crate) struct EmberScreen {
    tree: UiTree,
    avatar: Option<Avatar>,
    ids: Ids,
    actions: Vec<(WidgetId, Action)>,
    view: View,
    feed: Option<Feed>,
    demo: bool,
    connected: bool,
    page: Page,
    scope: Scope,
    scope_chosen: bool,
    project: Option<Scope>,
    memory_scope: Scope,
    memory_edit: Option<String>,
    memory_revision: Option<u64>,
    settings_dirty: bool,
    agent_choice: AgentKind,
    /// Whether the scope is inside a Git repository (checked when the scope changes).
    git: (Scope, bool),
    attachments: Vec<Attachment>,
    share_open: bool,
    preview: Option<Preview>,
    preview_pending: Option<PendingPreview>,
    pending: Option<Pending>,
    notice: String,
    show_archived: bool,
    activity_filter: ActivityFilter,
    discovery_scope: Scope,
    history_query: String,
    history_search_ids: std::collections::HashSet<String>,
    history_anchor: Option<String>,
    history_scroll_reset: Option<bool>,
    activity_query: String,
    activity_search_ids: std::collections::HashSet<String>,
    reuse_drafts: [Option<PreparedReuse>; 2],
    reuse_pending: Option<reuse::PendingReuse>,
    diff_pending: Option<PendingDiff>,
    refresh_needed: bool,
    narrow: Option<bool>,
    explanations: std::collections::HashMap<WidgetId, WidgetId>,
    /// The search rows a person opened (conversation, activity). A row with a
    /// query stays open whatever this says.
    search_open: [bool; 2],
    /// Whether the new-request form was opened. It also stays open while it holds
    /// a draft, and when there is nothing in the list to show instead.
    request_form_open: bool,
    /// The settings were saved and not changed since: the save button says so.
    settings_saved: bool,
    /// The history showed the welcome (no messages) when it was last built.
    welcome_shown: bool,
    /// The action whose control had focus when a preview opened; focus goes back
    /// to it when the preview closes.
    preview_return: Option<Action>,
    /// The editor drawn with the focus ring's edge.
    ringed_editor: Option<WidgetId>,
}

impl EmberScreen {
    pub fn demo(kind: &str, avatar: Option<Avatar>) -> Self {
        let mut screen = Self::new(crate::demo::view(kind), None, true, avatar);
        screen.project = Some(crate::demo::scope());
        screen.scope = crate::demo::scope();
        screen.memory_scope = crate::demo::scope();
        screen.page = match kind {
            "requests" | "error" | "change" | "attention" => Page::Requests,
            "memory" => Page::Memory,
            "settings" => Page::Settings,
            _ => Page::Conversation,
        };
        screen.set_field(screen.ids.project_path, "/workspace/Noa".into());
        screen.set_area(screen.ids.memory_text, "説明は日本語で、要点から。".into());
        screen
    }

    pub fn live(
        root: PathBuf,
        executable: PathBuf,
        repository: Option<PathBuf>,
        wake: Arc<dyn Fn() + Send + Sync>,
        avatar: Option<Avatar>,
    ) -> Self {
        let feed = Feed::start(root, executable, repository, wake);
        Self::new(View::default(), Some(feed), false, avatar)
    }

    fn new(view: View, feed: Option<Feed>, demo: bool, avatar: Option<Avatar>) -> Self {
        let mut tree = UiTree::new();
        crate::appearance::install(&mut tree, style::theme());
        tree.set_theme(style::readable_roles(tree.theme().clone()));
        let (ids, actions) = views::build(&mut tree, avatar);
        let mut screen = Self {
            tree,
            avatar,
            ids,
            actions,
            view,
            feed,
            demo,
            connected: demo,
            page: Page::Conversation,
            scope: Scope::Global,
            scope_chosen: false,
            project: None,
            memory_scope: Scope::Global,
            memory_edit: None,
            memory_revision: None,
            settings_dirty: false,
            agent_choice: AgentKind::default(),
            git: (Scope::Global, false),
            attachments: Vec::new(),
            share_open: false,
            preview: None,
            preview_pending: None,
            pending: None,
            notice: String::new(),
            show_archived: false,
            activity_filter: ActivityFilter::All,
            discovery_scope: Scope::Global,
            history_query: String::new(),
            history_search_ids: std::collections::HashSet::new(),
            history_anchor: None,
            history_scroll_reset: None,
            activity_query: String::new(),
            activity_search_ids: std::collections::HashSet::new(),
            reuse_drafts: [None, None],
            reuse_pending: None,
            diff_pending: None,
            refresh_needed: true,
            narrow: None,
            explanations: std::collections::HashMap::new(),
            search_open: [false; 2],
            request_form_open: false,
            settings_saved: false,
            welcome_shown: false,
            preview_return: None,
            ringed_editor: None,
        };
        screen.sync_settings();
        screen.sync_chrome();
        screen
    }

    fn field(&self, id: WidgetId) -> String {
        self.tree
            .get::<TextField>(id)
            .map(|field| field.text().to_owned())
            .unwrap_or_default()
    }
    fn area(&self, id: WidgetId) -> String {
        self.tree
            .get::<TextArea>(id)
            .map(|area| area.text().to_owned())
            .unwrap_or_default()
    }
    fn set_field(&mut self, id: WidgetId, value: String) {
        self.tree
            .update::<TextField, _>(id, |field, cx| field.set_text(cx, value));
    }
    fn set_area(&mut self, id: WidgetId, value: String) {
        self.tree
            .update::<TextArea, _>(id, |area, cx| area.set_text(cx, value));
    }
    fn label(&mut self, id: WidgetId, value: impl Into<String>) {
        let value = value.into();
        self.tree
            .update::<Label, _>(id, |label, cx| label.set_text(cx, value));
    }

    fn job(&mut self, job: Job) -> Result<(), String> {
        if self.demo {
            return Err("デモ表示では外部への送信・実行を行いません".into());
        }
        self.feed
            .as_ref()
            .ok_or("サービスに接続していません")?
            .send(job)
    }

    fn command(&mut self, command: Command, completion: Completion) -> Result<(), String> {
        if self.pending.is_some() {
            return Err("前の操作の受付を確認してから、次の操作を行ってください".into());
        }
        let id = ember::client::request_id();
        self.job(Job::Command {
            request_id: id.clone(),
            intent: command.clone(),
        })?;
        self.pending = Some(Pending {
            id,
            command,
            completion,
            in_flight: true,
        });
        self.notice = "操作を受け付けています…".into();
        Ok(())
    }

    fn request_preview(
        &mut self,
        run_id: Option<String>,
        job: impl FnOnce(String) -> Job,
    ) -> Result<(), String> {
        // Navigation invalidates the result, but keeps this slot until the
        // worker replies so repeated clicks cannot grow its queued reads.
        if self.preview_pending.is_some() {
            return Err(
                "プレビューを読み込んでいます。完了してからもう一度開いてください。".into(),
            );
        }
        let id = ember::client::request_id();
        self.job(job(id.clone()))?;
        self.invalidate_previews();
        self.preview_pending = Some(PendingPreview {
            id,
            scope: self.scope.clone(),
            page: self.page,
            run_id,
            invalidated: false,
        });
        Ok(())
    }

    fn invalidate_previews(&mut self) {
        if let Some(pending) = &mut self.preview_pending {
            pending.invalidated = true;
        }
        if let Some(pending) = &mut self.diff_pending {
            pending.invalidated = true;
        }
    }

    fn accept_preview(&mut self, request_id: &str) -> bool {
        if self
            .preview_pending
            .as_ref()
            .is_none_or(|pending| pending.id != request_id)
        {
            return false;
        }
        let pending = self.preview_pending.take().unwrap();
        !pending.invalidated
            && pending.scope == self.scope
            && pending.page == self.page
            && self.preview.is_none()
            && pending.run_id.as_ref().is_none_or(|id| {
                self.view
                    .state
                    .runs
                    .iter()
                    .any(|run| run.id == *id && run.scope == pending.scope)
            })
    }

    fn attachment_paths(&self) -> Vec<String> {
        self.attachments
            .iter()
            .map(|attachment| attachment.path.clone())
            .collect()
    }

    fn active_conversation(&self) -> Option<String> {
        self.view
            .state
            .runs
            .iter()
            .rev()
            .find(|run| {
                run.kind == RunKind::Conversation
                    && run.scope == self.scope
                    && !run.status.terminal()
            })
            .map(|run| run.id.clone())
    }

    /// Whether the selected scope is a Git project. Looked up again only when
    /// the scope changes (or a page is opened), not on every frame.
    fn refresh_git(&mut self) {
        if self.git.0 != self.scope {
            let git = match &self.scope {
                Scope::Global => false,
                Scope::Project { .. } if self.demo => true,
                Scope::Project { root } => std::path::Path::new(root).ancestors().any(|dir| {
                    let marker = dir.join(".git");
                    // Worktrees use a gitfile. A directory marker needs
                    // HEAD; an empty .git directory is not a repository.
                    // The service still performs the authoritative checks.
                    marker.is_file() || (marker.is_dir() && marker.join("HEAD").is_file())
                }),
            };
            self.git = (self.scope.clone(), git);
        }
    }

    fn act(&mut self, action: Action, text: &mut TextStore) -> Result<(), String> {
        let had_preview = self.preview_kind();
        let result = self.perform(action, text);
        self.moved_preview(had_preview);
        result
    }

    /// Whether a preview is open, and whether it is a deletion waiting for its
    /// confirming press.
    fn preview_kind(&self) -> Option<bool> {
        self.preview
            .as_ref()
            .map(|preview| matches!(preview, Preview::Confirm(..)))
    }

    /// Focus enters a preview on its 「戻る」 when it opens, and goes back to the
    /// control that opened it when it closes. A deletion that waits for its
    /// confirming press always starts on 「戻る」, so the next Space (or the same
    /// key held down) cancels it instead of confirming it.
    fn moved_preview(&mut self, had_preview: Option<bool>) {
        match (had_preview, self.preview_kind()) {
            (None, Some(_)) | (Some(false), Some(true)) => {
                self.sync_chrome();
                self.tree.set_focus(Some(self.ids.preview_back));
            }
            (Some(_), None) => self.return_from_preview(),
            _ => {}
        }
    }

    /// Focus goes back to the control that opened the preview, or to the page's
    /// tab when that control is gone (a deleted run's card).
    fn return_from_preview(&mut self) {
        let opener = self.preview_return.take().and_then(|action| {
            self.actions
                .iter()
                .find(|(id, candidate)| *candidate == action && !self.hidden(*id))
                .map(|(id, _)| *id)
        });
        let id = opener.unwrap_or(self.ids.navigation_buttons[self.page.index()]);
        self.tree.set_focus(Some(id));
    }

    /// Whether `id` or a container around it is hidden.
    fn hidden(&self, id: WidgetId) -> bool {
        std::iter::once(id)
            .chain(self.tree.ancestors(id))
            .any(|id| self.tree.is_hidden(id))
    }

    fn perform(&mut self, action: Action, text: &mut TextStore) -> Result<(), String> {
        self.refresh_git();
        if matches!(
            action,
            Action::Page(_)
                | Action::ApplyProject
                | Action::Suggest(_)
                | Action::Remember(_)
                | Action::EditMemory(_)
                | Action::ClosePreview
        ) {
            self.invalidate_previews();
        }
        match action {
            Action::Page(page) => {
                self.git = (Scope::Global, false);
                self.refresh_git();
                self.page = page;
                self.preview = None;
                if page == Page::Requests {
                    self.activity_filter = ActivityFilter::All;
                }
                if page == Page::Memory
                    && self.memory_edit.is_none()
                    && self.area(self.ids.memory_text).is_empty()
                {
                    self.memory_scope = self.scope.clone();
                }
                self.refresh_needed = true;
            }
            Action::FilterActivity(filter) => {
                self.activity_filter = filter;
                self.refresh_needed = true;
            }
            Action::OpenSearch(page) => {
                let field = if page == Page::Conversation {
                    self.ids.history_search
                } else {
                    self.ids.activity_search
                };
                self.search_open[reuse::index(page)] = true;
                self.page = page;
                self.preview = None;
                self.sync_chrome();
                self.tree.set_focus(Some(field));
            }
            Action::NewRequest => {
                self.request_form_open = true;
                self.sync_chrome();
                self.tree
                    .update::<ScrollView, _>(self.ids.request_scroll, |scroll, cx| {
                        scroll.set_offset(cx, 0.0)
                    });
                self.tree.set_focus(Some(self.ids.objective));
            }
            Action::CloseRequestForm => {
                self.request_form_open = false;
                self.sync_chrome();
                self.tree.set_focus(Some(self.ids.new_request));
            }
            Action::SearchHistory
            | Action::ClearHistorySearch
            | Action::OlderHistory
            | Action::NewerHistory
            | Action::LatestHistory
            | Action::SearchActivity
            | Action::ClearActivitySearch => {
                self.discover(&action)?;
                let closed = match action {
                    Action::ClearHistorySearch => Some((0, self.ids.history_search_toggle)),
                    Action::ClearActivitySearch => Some((1, self.ids.activity_search_toggle)),
                    _ => None,
                };
                if let Some((index, toggle)) = closed {
                    self.search_open[index] = false;
                    self.sync_chrome();
                    self.tree.set_focus(Some(toggle));
                }
            }
            Action::ShowAttention => {
                self.discover(&Action::ClearActivitySearch)?;
                self.search_open[reuse::index(Page::Requests)] = false;
                self.activity_filter = ActivityFilter::NeedsAttention;
                self.sync_chrome();
                let chip = ActivityFilter::ALL
                    .iter()
                    .position(|filter| *filter == ActivityFilter::NeedsAttention)
                    .map(|index| self.ids.activity_filters[index]);
                self.tree.set_focus(chip);
            }
            Action::PrepareReuse(run_id, mode) => self.prepare_reuse(run_id, mode)?,
            Action::ReviewReuse(page) => self.review_reuse(page)?,
            Action::ClearReuse(page) => {
                self.reuse_drafts[reuse::index(page)] = None;
                self.notice =
                    "保存済みの資料・結果の参照を外しました。入力中の文章は残しています。".into();
            }
            Action::ChangePreview(run_id) => {
                if self.diff_pending.is_some() {
                    return Err("差分を読み取っています。会話や他の依頼は続けられます。".into());
                }
                let id = ember::client::request_id();
                self.job(Job::ChangePreview {
                    request_id: id.clone(),
                    run_id: run_id.clone(),
                })?;
                self.invalidate_previews();
                self.diff_pending = Some(PendingDiff {
                    id,
                    run_id,
                    scope: self.scope.clone(),
                    page: self.page,
                    invalidated: false,
                });
                self.notice = "保存された作業場所を確認し、現在の差分を読み取っています…".into();
            }
            Action::PickAgent(kind) => {
                if !self.agent_installed(kind) {
                    return Err(format!(
                        "{} はログインシェルで見つかりません。インストールしてログインしてください",
                        kind.command()
                    ));
                }
                self.agent_choice = kind;
                self.settings_dirty = true;
                self.settings_saved = false;
            }
            Action::ResolveChange(run_id) => {
                self.command(Command::ResolveChange { run_id }, Completion::Resolved)?
            }
            Action::FocusRun(run_id) => {
                self.job(Job::FocusRun(run_id))?;
                self.notice = "ペインを開いています…".into();
            }
            Action::Suggest(suggestion) => {
                if suggestion == Suggestion::Change && !self.git.1 {
                    return Err(NOT_GIT.into());
                }
                let (page, editor, prompt) = match suggestion {
                    Suggestion::Conversation => (
                        Page::Conversation,
                        self.ids.composer,
                        "考えを整理するのを手伝って。\n\n",
                    ),
                    Suggestion::Document => (
                        Page::Requests,
                        self.ids.objective,
                        "次の内容を文書にまとめてください。\n\n",
                    ),
                    Suggestion::Research => (
                        Page::Requests,
                        self.ids.objective,
                        "添えた資料を調べて、要点と根拠を整理してください。\n\n",
                    ),
                    Suggestion::Change => (
                        Page::Requests,
                        self.ids.objective,
                        "次の変更を、専用の worktree で行ってください。\n\n",
                    ),
                };
                // Suggestions start an editable draft. They never replace work in
                // progress or confirm an IME composition on the user's behalf.
                if self.area(editor).is_empty() && !self.composing(editor) {
                    self.set_area(editor, prompt.into());
                    if page == Page::Requests {
                        self.tree
                            .update::<PopUpButton, _>(self.ids.kind, |picker, cx| {
                                picker.set_selected(
                                    cx,
                                    match suggestion {
                                        Suggestion::Research => 1,
                                        Suggestion::Change => 2,
                                        _ => 0,
                                    },
                                )
                            });
                    }
                }
                self.page = page;
                self.preview = None;
                if page == Page::Requests {
                    self.activity_filter = ActivityFilter::All;
                    self.request_form_open = true;
                }
                self.sync_chrome();
                self.tree.set_focus(Some(editor));
                self.refresh_needed = true;
            }
            Action::Send => {
                let draft = self.area(self.ids.composer);
                if draft.trim().is_empty() {
                    return Err("相談したい内容を入力してください".into());
                }
                if draft.len() > ember::model::MAX_TEXT_BYTES {
                    return Err("入力は64KiB以内に整理してください".into());
                }
                let paths = self.attachment_paths();
                let (command, completion) = self
                    .reuse_command(Page::Conversation, RunKind::Conversation, &draft, &paths)?
                    .unwrap_or_else(|| {
                        (
                            Command::Send {
                                text: draft.clone(),
                                scope: self.scope.clone(),
                                attachments: paths.clone(),
                            },
                            Completion::Composer(draft, paths),
                        )
                    });
                self.command(command, completion)?;
            }
            Action::Start => {
                let (command, completion) = self.start_command()?;
                self.command(command, completion)?;
            }
            Action::StopConversation => {
                let run_id = self
                    .active_conversation()
                    .ok_or("この会話に進行中の応答はありません")?;
                self.command(Command::CancelRun { run_id }, Completion::Other)?;
            }
            Action::Cancel(run_id) => {
                self.command(Command::CancelRun { run_id }, Completion::Other)?
            }
            Action::Attachments => self.share_open = !self.share_open,
            Action::PreviewFile => {
                let path = self.field(self.ids.attachment_path);
                if path.trim().is_empty() {
                    return Err("共有する資料の絶対パスを入力してください".into());
                }
                let scope = self.scope.clone();
                self.request_preview(None, |request_id| Job::PreviewFile {
                    request_id,
                    path,
                    scope,
                })?;
                self.notice = "資料を読み込んでいます。まだ共有していません。".into();
            }
            Action::ClearAttachments => {
                self.attachments.clear();
                self.notice = "共有する資料を外しました".into();
            }
            Action::SharePreview => {
                let Some(Preview::Attachment { attachment, scope }) = self.preview.take() else {
                    return Err("共有前に資料を確認してください".into());
                };
                if scope != self.scope {
                    return Err("参照範囲が変わりました。資料をもう一度確認してください".into());
                }
                if self.attachments.len() >= ember::model::MAX_ATTACHMENTS
                    && !self.attachments.iter().any(|a| a.path == attachment.path)
                {
                    return Err("一度に共有できる資料は8件までです".into());
                }
                self.attachments.retain(|a| a.path != attachment.path);
                self.attachments.push(attachment);
                self.share_open = false;
                self.notice =
                    "次に送信する内容へ資料を添えます。送信時の内容が共有されます。".into();
            }
            Action::Artifact(id) => {
                let run = self
                    .view
                    .state
                    .runs
                    .iter()
                    .find(|run| run.id == id)
                    .ok_or("依頼が見つかりません")?;
                let title = run
                    .artifact
                    .as_ref()
                    .map_or_else(|| run.kind.label().to_owned(), |a| a.title.clone());
                if self.demo {
                    self.open_text(
                        title,
                        run.answer.clone().unwrap_or_default(),
                        "デモの成果物です。実際の調査結果ではありません。",
                    );
                } else {
                    self.request_preview(Some(id.clone()), |request_id| Job::Artifact {
                        request_id,
                        run_id: id,
                        title,
                    })?;
                    self.notice = "保存した成果物を確認しています…".into();
                }
            }
            Action::ReadMessage(id) => {
                let message = self
                    .view
                    .state
                    .messages
                    .iter()
                    .find(|message| message.id == id)
                    .ok_or("会話が見つかりません")?;
                self.open_text(
                    format!("{} · {}", message.role.label(), message.scope.label()),
                    message.content.clone(),
                    "読み取り専用 · テキストを選択してコピーできます",
                );
            }
            Action::Remember(id) => {
                let message = self
                    .view
                    .state
                    .messages
                    .iter()
                    .find(|message| message.id == id)
                    .ok_or("保存する会話が見つかりません")?;
                let value = message.content.clone();
                let scope = message.scope.clone();
                self.memory_edit = None;
                self.memory_revision = None;
                self.memory_scope = scope;
                self.set_area(self.ids.memory_text, value);
                self.page = Page::Memory;
                self.preview = None;
                self.notice = "保存内容と使う範囲を確認して、「記憶に保存」を選んでください".into();
            }
            Action::EditMemory(id) => {
                let memory = self
                    .view
                    .state
                    .memories
                    .iter()
                    .find(|memory| memory.id == id)
                    .ok_or("記憶が見つかりません")?
                    .clone();
                self.edit_memory(memory);
            }
            Action::SaveMemory => {
                let value = self.area(self.ids.memory_text);
                if value.trim().is_empty() || value.len() > 4096 {
                    return Err("記憶は空でない4KiB以内の文章にしてください".into());
                }
                self.command(
                    Command::SaveMemory {
                        id: self.memory_edit.clone(),
                        expected_revision: self.memory_revision,
                        scope: self.memory_scope.clone(),
                        text: value.clone(),
                    },
                    Completion::Memory {
                        id: self.memory_edit.clone(),
                        scope: self.memory_scope.clone(),
                        text: value,
                    },
                )?;
            }
            Action::NewMemory => {
                self.memory_edit = None;
                self.memory_revision = None;
                self.memory_scope = self.scope.clone();
                self.set_area(self.ids.memory_text, String::new());
            }
            Action::DeleteMemory(id) => {
                let memory = self
                    .view
                    .state
                    .memories
                    .iter()
                    .find(|memory| memory.id == id)
                    .ok_or("記憶が見つかりません")?
                    .clone();
                let name = self.memory_name(&memory);
                self.open_text(
                    "記憶を削除".into(),
                    format!(
                        "対象: {name}\n\n{}\n\n使う範囲: {}",
                        memory.text,
                        scope_description(&memory.scope)
                    ),
                    "この記憶を削除し、今後の応答で使わないようにします。必要な内容は先にコピーしてください。",
                );
                self.preview = Some(Preview::Confirm(
                    Command::DeleteMemory {
                        id,
                        expected_revision: memory.revision,
                    },
                    name,
                ));
            }
            Action::SaveSettings => {
                let settings = Settings {
                    agent: self.picked_agent(),
                    notifications: self
                        .tree
                        .get::<Checkbox>(self.ids.notifications)
                        .is_some_and(|checkbox| checkbox.state() == CheckState::On),
                };
                self.command(
                    Command::UpdateSettings {
                        settings: settings.clone(),
                    },
                    Completion::Settings(settings),
                )?;
            }
            Action::ApplyProject => {
                let path = self.field(self.ids.project_path);
                if path.trim().is_empty() {
                    return Err("プロジェクトのフォルダーを指定してください".into());
                }
                self.job(Job::Project(path))?;
                self.scope_chosen = true;
                self.notice = "プロジェクトを確認しています…".into();
            }
            Action::Reconnect => {
                self.job(Job::Reconnect)?;
                self.notice = "再接続しています…".into();
            }
            Action::RetryPending => {
                let pending = self.pending.as_ref().ok_or("確認中の操作はありません")?;
                if !pending.in_flight {
                    self.job(Job::Command {
                        request_id: pending.id.clone(),
                        intent: pending.command.clone(),
                    })?;
                    if let Some(pending) = &mut self.pending {
                        pending.in_flight = true;
                    }
                    self.notice = "同じ操作の受付を再確認しています…".into();
                }
            }
            Action::Archive(run_id, archived) => {
                self.command(Command::ArchiveRun { run_id, archived }, Completion::Other)?
            }
            Action::ShowArchived => {
                self.show_archived = !self.show_archived;
                self.refresh_needed = true;
            }
            Action::DeleteRun(run_id) => {
                let run = self
                    .view
                    .state
                    .runs
                    .iter()
                    .find(|run| run.id == run_id)
                    .ok_or("削除する依頼が見つかりません")?;
                let name = self.run_name(run);
                let body = format!(
                    "対象: {name}\n{} · {}{}\n\nこの依頼と保存した成果物を削除します。必要な内容は先にコピーしてください。",
                    run.kind.label(),
                    run.status.label(),
                    if run.archived { " · 保管済み" } else { "" },
                );
                self.open_text(
                    "依頼を削除".into(),
                    body,
                    "削除する対象を確認してください。",
                );
                self.preview = Some(Preview::Confirm(Command::DeleteRun { run_id }, name));
            }
            Action::ClearConversation => {
                self.open_text(
                    "この範囲の会話と依頼を削除".into(),
                    format!(
                        "対象: {}\n\nこの範囲のすべての会話と依頼（保管済みを含む）、保存した成果物、引継ぎのコピーを削除し、今後の応答で参照しないようにします。\n\n変更の依頼に付属する削除可能な worktree も削除します。未コミットの変更などが残り Git が削除を拒否した場合は、会話と依頼を残します。\n\n保存した記憶と他の範囲の履歴は残ります。必要な内容は先にコピーしてください。",
                        scope_description(&self.scope)
                    ),
                    "実行中の依頼がある場合は、先に停止してください。",
                );
                self.preview = Some(Preview::Confirm(
                    Command::ClearConversation {
                        scope: self.scope.clone(),
                    },
                    scope_description(&self.scope),
                ));
            }
            Action::Confirm => {
                let Some(Preview::Confirm(command, _)) = self.preview.take() else {
                    return Ok(());
                };
                self.command(command, Completion::Other)?;
            }
            Action::PrepareHandoff(id) => {
                self.request_preview(Some(id.clone()), |request_id| Job::PrepareHandoff {
                    request_id,
                    run_id: id,
                })?;
                self.notice = "Workflowへの引継ぎ内容を準備しています…".into();
            }
            Action::OpenHandoff => {
                let Some(Preview::Handoff(path)) = &self.preview else {
                    return Err("引継ぎ内容を先に確認してください".into());
                };
                self.job(Job::OpenHandoff(path.clone()))?;
            }
            Action::ClosePreview => self.preview = None,
            Action::Export => {
                self.request_preview(None, |request_id| Job::Export { request_id })?;
                self.notice = "保存したデータを読み込んでいます…".into();
            }
        }
        self.sync_chrome();
        if self.refresh_needed && !self.in_overlay() {
            self.refresh_lists(text);
        }
        Ok(())
    }

    /// The request the 依頼 form would send, or why it cannot be sent.
    fn start_command(&self) -> Result<(Command, Completion), String> {
        let objective = self.area(self.ids.objective);
        if objective.trim().is_empty() {
            return Err("依頼の目的を入力してください".into());
        }
        if objective.len() > ember::model::MAX_TEXT_BYTES {
            return Err("依頼の目的は64KiB以内に整理してください".into());
        }
        let kind = self.selected_kind();
        if kind == RunKind::Change && !self.git.1 {
            return Err(NOT_GIT.into());
        }
        let paths = self.attachment_paths();
        if let Some(reused) = self.reuse_command(Page::Requests, kind, &objective, &paths)? {
            return Ok(reused);
        }
        Ok((
            Command::StartRun {
                kind,
                objective: objective.clone(),
                scope: self.scope.clone(),
                attachments: paths.clone(),
            },
            Completion::Objective(objective, paths),
        ))
    }

    fn selected_kind(&self) -> RunKind {
        match self
            .tree
            .get::<PopUpButton>(self.ids.kind)
            .map_or(0, PopUpButton::selected)
        {
            0 => RunKind::Document,
            1 => RunKind::Research,
            _ => RunKind::Change,
        }
    }

    fn agent_installed(&self, kind: AgentKind) -> bool {
        self.view
            .readiness
            .agents
            .as_ref()
            .is_none_or(|found| found.contains(&kind))
    }

    fn edit_memory(&mut self, memory: MemoryEntry) {
        self.memory_edit = Some(memory.id);
        self.memory_revision = Some(memory.revision);
        self.memory_scope = memory.scope;
        self.set_area(self.ids.memory_text, memory.text);
        self.page = Page::Memory;
        self.preview = None;
        self.tree.set_focus(Some(self.ids.memory_text));
    }

    fn open_text(&mut self, title: String, body: String, note: &str) {
        if self.preview.is_none() {
            self.preview_return = self.tree.focused().and_then(|focused| {
                self.actions
                    .iter()
                    .find(|(id, _)| *id == focused)
                    .map(|(_, action)| action.clone())
            });
        }
        self.invalidate_previews();
        self.label(self.ids.preview_title, visible(&title));
        self.label(self.ids.preview_note, note);
        self.tree
            .update::<TextView, _>(self.ids.preview_body, |view, cx| {
                view.set_text(cx, visible(&body))
            });
        self.preview = Some(Preview::Text);
    }

    fn complete(&mut self, pending: Pending, view: View) {
        let saved_memory_revision = match &pending.command {
            Command::SaveMemory {
                expected_revision, ..
            } => *expected_revision,
            _ => None,
        };
        match pending.completion {
            Completion::Composer(value, paths) => {
                let same_scope = matches!(
                    &pending.command,
                    Command::Send { scope, .. } if scope == &self.scope
                );
                if same_scope
                    && self.area(self.ids.composer) == value
                    && !self.composing(self.ids.composer)
                {
                    self.set_area(self.ids.composer, String::new());
                }
                if same_scope && self.attachment_paths() == paths {
                    self.attachments.clear();
                }
                self.notice = "相談を受け付けました".into();
            }
            Completion::Objective(value, paths) => {
                self.activity_filter = ActivityFilter::All;
                let same_target = matches!(
                    &pending.command,
                    Command::StartRun { scope, kind, .. }
                        if scope == &self.scope && *kind == self.selected_kind()
                );
                if same_target
                    && self.area(self.ids.objective) == value
                    && !self.composing(self.ids.objective)
                {
                    self.set_area(self.ids.objective, String::new());
                }
                if same_target && self.attachment_paths() == paths {
                    self.attachments.clear();
                }
                if self.area(self.ids.objective).is_empty() {
                    self.request_form_open = false;
                }
                self.notice =
                    "依頼を受け付けました。アクティビティで進み具合を確認できます。".into();
            }
            Completion::Reused {
                page,
                kind,
                source,
                mode,
                scope,
                objective,
                paths,
            } => {
                let index = reuse::index(page);
                let editor = if page == Page::Conversation {
                    self.ids.composer
                } else {
                    self.ids.objective
                };
                let same_source = self.reuse_drafts[index].as_ref().is_some_and(|draft| {
                    draft.run_id == source && draft.mode == mode && draft.scope == scope
                });
                let same_kind = if page == Page::Conversation {
                    kind == RunKind::Conversation
                } else {
                    self.selected_kind() == kind
                };
                if same_source
                    && same_kind
                    && self.scope == scope
                    && self.area(editor) == objective
                    && !self.composing(editor)
                {
                    self.set_area(editor, String::new());
                    self.reuse_drafts[index] = None;
                }
                if same_source
                    && same_kind
                    && self.scope == scope
                    && self.attachment_paths() == paths
                {
                    self.attachments.clear();
                }
                self.activity_filter = ActivityFilter::All;
                self.notice = "元の依頼を残し、新しい依頼として受け付けました。".into();
            }
            Completion::Memory { id, scope, text } => {
                if self.memory_edit == id
                    && self.memory_scope == scope
                    && self.area(self.ids.memory_text) == text
                    && !self.composing(self.ids.memory_text)
                {
                    self.set_area(self.ids.memory_text, String::new());
                    self.memory_edit = None;
                    self.memory_revision = None;
                } else if self.memory_edit == id
                    && id.is_some()
                    && self.memory_revision == saved_memory_revision
                    && let Some(revision) = saved_memory_revision
                {
                    // A retried receipt returns today's view, which may
                    // include another window's later save. Only our own
                    // accepted write advances this editor's baseline.
                    self.memory_revision = revision.checked_add(1);
                }
                self.notice = "記憶を保存しました".into();
            }
            Completion::Settings(settings) => {
                self.settings_dirty = self.picked_agent() != settings.agent
                    || self
                        .tree
                        .get::<Checkbox>(self.ids.notifications)
                        .is_some_and(|checkbox| checkbox.state() == CheckState::On)
                        != settings.notifications;
                self.settings_saved = !self.settings_dirty;
                self.notice = "設定を保存しました".into();
            }
            Completion::Resolved => {
                self.notice =
                    "確認済みにしました。このリポジトリの新しい変更と、この依頼の削除ができます"
                        .into()
            }
            Completion::Other => self.notice = "操作を反映しました".into(),
        }
        self.receive_view(view);
    }

    fn receive_view(&mut self, view: View) {
        self.connected = true;
        self.view = view;
        if let Some(Preview::Confirm(command, _)) = &self.preview {
            let present = match command {
                Command::DeleteRun { run_id } => {
                    self.view.state.runs.iter().any(|run| run.id == *run_id)
                }
                Command::DeleteMemory { id, .. } => self
                    .view
                    .state
                    .memories
                    .iter()
                    .any(|memory| memory.id == *id),
                _ => true,
            };
            if !present {
                // What the confirmation names is gone: never send it for
                // something else.
                self.preview = None;
                self.notice = "削除の対象がなくなったため、確認を閉じました".into();
            }
        }
        self.refresh_search_results();
        self.sync_settings();
        self.refresh_needed = true;
    }

    fn receive(&mut self, update: Update) {
        let had_preview = self.preview_kind();
        self.accept(update);
        self.moved_preview(had_preview);
    }

    fn accept(&mut self, update: Update) {
        match update {
            Update::Connected(view) => {
                self.notice.clear();
                self.receive_view(view);
            }
            Update::View(view) => self.receive_view(view),
            Update::Disconnected(error) => {
                self.connected = false;
                self.notice = error;
            }
            Update::Command { request_id, result } => {
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.id == request_id)
                {
                    match result {
                        Ok(view) => {
                            if let Some(pending) = self.pending.take() {
                                self.complete(pending, view);
                            }
                        }
                        Err(error) => {
                            if error.outcome_unknown {
                                if let Some(pending) = &mut self.pending {
                                    pending.in_flight = false;
                                }
                                self.notice = format!(
                                    "{} · 入力は保持しています。受付を再確認できます。",
                                    error.message
                                );
                            } else {
                                self.pending = None;
                                self.notice = error.message;
                            }
                        }
                    }
                }
            }
            Update::Attachment {
                request_id,
                scope,
                result,
            } => {
                if self.accept_preview(&request_id) {
                    match result {
                        Ok(attachment) if scope == self.scope => {
                            self.open_text("共有する資料を確認".into(),attachment.text.clone(),"「この内容を共有」で次の送信に添付します。送信時点のファイル内容が共有されます。");
                            self.label(
                                self.ids.preview_note,
                                format!(
                                    "{} · {} bytes\n送信時のファイル内容を共有します。",
                                    visible(&attachment.path),
                                    attachment.bytes
                                ),
                            );
                            self.preview = Some(Preview::Attachment { attachment, scope });
                        }
                        Ok(_) => {
                            self.notice =
                                "参照範囲が変わったため、資料をもう一度確認してください".into()
                        }
                        Err(error) => self.notice = error,
                    }
                }
            }
            Update::Text {
                request_id,
                title,
                result,
            } => {
                if self.accept_preview(&request_id) {
                    match result {
                        Ok(body) => self.open_text(
                            title,
                            body,
                            "読み取り専用 · テキストを選択してコピーできます",
                        ),
                        Err(error) => self.notice = error,
                    }
                }
            }
            Update::Reuse { request_id, result } => self.receive_reuse(request_id, result),
            Update::ChangePreview { request_id, result } => {
                if self
                    .diff_pending
                    .as_ref()
                    .is_some_and(|pending| pending.id == request_id)
                {
                    let pending = self.diff_pending.take().unwrap();
                    if !pending.invalidated
                        && pending.scope == self.scope
                        && pending.page == self.page
                        && self.preview.is_none()
                        && self.view.state.runs.iter().any(|run| {
                            run.id == pending.run_id
                                && run.scope == pending.scope
                                && run.status.terminal()
                                && !run.held
                        })
                    {
                        match result {
                            Ok(body) => self.open_text(format!("変更の差分 · {}", pending.run_id), body, "読み取り専用 · 現在の worktree と作成時のコミットとの差分です。変更や取り込みは行いません。"),
                            Err(error) => self.notice = error,
                        }
                    }
                }
            }
            Update::Project { initial, result } => match result {
                Ok(scope) => {
                    self.project = Some(scope.clone());
                    if !initial || !self.scope_chosen {
                        self.scope = scope.clone();
                        if self.memory_edit.is_none() {
                            self.memory_scope = scope.clone();
                        }
                        self.attachments.clear();
                    }
                    if let Scope::Project { root } = scope {
                        self.set_field(self.ids.project_path, root);
                    }
                    self.refresh_needed = true;
                    self.notice="プロジェクトを選びました。依頼を実行するとエージェントはこの範囲のファイルを読み取れます。選んだだけでは送信しません。".into();
                }
                Err(error) => self.notice = error,
            },
            Update::Focus(result) => {
                self.notice = match result {
                    Ok(()) => "ペインを前面に出しました".into(),
                    Err(error) => format!("ペインを開けません: {}", excerpt(&error, 200)),
                };
            }
            Update::Handoff { request_id, result } => {
                if self.accept_preview(&request_id) {
                    match result {
                        Ok(preview) => {
                            self.open_text(
                                preview.title,
                                preview.objective,
                                "Workflowの開始画面を開きます。ここでは開発を開始しません。",
                            );
                            self.label(
                                self.ids.preview_note,
                                format!(
                                    "{}\nWorkflowの開始画面で目的を確認してから実行します。",
                                    preview.repo.display()
                                ),
                            );
                            self.preview = Some(Preview::Handoff(preview.path));
                        }
                        Err(error) => self.notice = error,
                    }
                }
            }
            Update::HandoffOpened(result) => {
                self.notice=match result {
                    Ok(())=>"Workflowの起動を要求しました。開いた開始画面で実行してください。状況・結果はWorkflowで確認できます。".into(),
                    Err(error)=>error,
                };
            }
        }
        self.sync_chrome();
    }

    /// The scope picker chose `selected` (0: personal, 1: the project). A
    /// deletion waiting for its confirming press is dropped when the scope
    /// changes; the focus stays on the picker the person is using.
    fn select_scope(&mut self, selected: usize) {
        self.scope_chosen = true;
        let scope = if selected == 0 {
            Some(Scope::Global)
        } else {
            self.project.clone()
        };
        let Some(scope) = scope else {
            self.notice = "設定でプロジェクトのフォルダーを選んでください".into();
            return;
        };
        if scope != self.scope {
            self.attachments.clear();
            self.notice = "参照範囲を切り替え、共有資料を外しました".into();
            if self.preview_kind() == Some(true) {
                self.preview = None;
                self.preview_return = None;
                self.notice = "参照範囲を切り替え、削除の確認と共有資料を外しました".into();
            }
            self.scope = scope;
        }
        self.refresh_needed = true;
        if self.memory_edit.is_none() {
            self.memory_scope = self.scope.clone();
        }
    }

    fn picked_agent(&self) -> AgentKind {
        self.agent_choice
    }

    fn sync_settings(&mut self) {
        if !self.settings_dirty {
            self.agent_choice = self.view.state.settings.agent;
            let state = if self.view.state.settings.notifications {
                CheckState::On
            } else {
                CheckState::Off
            };
            self.tree
                .update::<Checkbox, _>(self.ids.notifications, |checkbox, cx| {
                    checkbox.set_state(cx, state)
                });
        }
    }

    fn in_overlay(&self) -> bool {
        self.tree.focused().is_some_and(|focused| {
            let overlays: Vec<_> = self.tree.overlays().collect();
            self.tree
                .ancestors(focused)
                .any(|id| overlays.contains(&id))
        })
    }

    /// ⌘F opens the page's search; Esc closes a preview (focus returns to what
    /// opened it) or a search row (clearing its query). Menus and IME text keep
    /// their own keys.
    fn shortcut(&self, event: &Event) -> Option<Action> {
        let Event::KeyDown { key, modifiers } = event else {
            return None;
        };
        if self.in_overlay() {
            return None;
        }
        match key {
            Key::Char('f') if modifiers.command && self.preview.is_none() => {
                matches!(self.page, Page::Conversation | Page::Requests)
                    .then_some(Action::OpenSearch(self.page))
            }
            Key::Escape if !modifiers.command => {
                if self.preview.is_some() {
                    return Some(Action::ClosePreview);
                }
                let focused = self.tree.focused()?;
                if focused == self.ids.history_search
                    && !self.field_composing(self.ids.history_search)
                {
                    Some(Action::ClearHistorySearch)
                } else if focused == self.ids.activity_search
                    && !self.field_composing(self.ids.activity_search)
                {
                    Some(Action::ClearActivitySearch)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn ring_focused_editor(&mut self) {
        let focused = self.tree.focused();
        let ringed = self
            .ids
            .editors
            .iter()
            .any(|(id, _)| Some(*id) == focused)
            .then_some(focused)
            .flatten();
        if ringed == self.ringed_editor {
            return;
        }
        for (id, base) in &self.ids.editors {
            if Some(*id) == ringed || Some(*id) == self.ringed_editor {
                self.tree
                    .set_inline_style(*id, style::editor_patch(base, Some(*id) == ringed));
            }
        }
        self.ringed_editor = ringed;
    }

    fn composing(&self, id: WidgetId) -> bool {
        self.tree
            .get::<TextArea>(id)
            .is_some_and(|area| !area.composition().is_empty())
    }
}

impl Screen for EmberScreen {
    fn tree(&self) -> &UiTree {
        &self.tree
    }
    fn tree_mut(&mut self) -> &mut UiTree {
        &mut self.tree
    }
    fn set_system_appearance(&mut self, appearance: noa_gpui_core::Appearance) {
        crate::appearance::system(&mut self.tree, appearance);
        let theme = style::readable_roles(self.tree.theme().clone());
        if *self.tree.theme() != theme {
            self.tree.set_theme(theme);
        }
    }
    fn prepare(&mut self, viewport: Size, text: &mut TextStore) -> bool {
        let narrow = viewport.width < 940.0;
        if self.narrow != Some(narrow) {
            self.narrow = Some(narrow);
            self.tree
                .update::<Container, _>(self.ids.shell, |container, cx| {
                    container.set_style(cx, views::shell_style(narrow))
                });
            self.tree
                .update::<Container, _>(self.ids.navigation, |container, cx| {
                    container.set_style(cx, views::navigation_style(narrow))
                });
        }
        if self.refresh_needed && !self.in_overlay() {
            self.refresh_lists(text);
        }
        self.sync_settings();
        self.sync_chrome();
        self.ring_focused_editor();
        self.tree.prepare(viewport, text).is_some()
    }
    fn woken(&mut self, text: &mut TextStore) {
        let updates = self.feed.as_ref().map(Feed::drain).unwrap_or_default();
        for update in updates {
            self.receive(update);
        }
        if self.refresh_needed && !self.in_overlay() {
            self.refresh_lists(text);
        }
    }
    fn dispatch(&mut self, event: Event, text: &mut TextStore) {
        if let Some(action) = self.shortcut(&event) {
            if let Err(error) = self.act(action, text) {
                self.notice = error;
                self.sync_chrome();
            }
            return;
        }
        if let Event::KeyDown {
            key: Key::Enter,
            modifiers,
        } = &event
            && !modifiers.command
            && !self.in_overlay()
            && self.preview.is_none()
        {
            let focused = self.tree.focused();
            let action = if focused == Some(self.ids.history_search)
                && !self.field_composing(self.ids.history_search)
            {
                Some(Action::SearchHistory)
            } else if focused == Some(self.ids.activity_search)
                && !self.field_composing(self.ids.activity_search)
            {
                Some(Action::SearchActivity)
            } else {
                None
            };
            if let Some(action) = action {
                if let Err(error) = self.act(action, text) {
                    self.notice = error;
                }
                return;
            }
        }
        if let Event::KeyDown {
            key: Key::Enter,
            modifiers,
        } = &event
            && modifiers.command
            && !self.in_overlay()
            && self.preview.is_none()
        {
            let focus = self.tree.focused();
            let action = if focus == Some(self.ids.composer) && !self.composing(self.ids.composer) {
                Some(Action::Send)
            } else if focus == Some(self.ids.objective) && !self.composing(self.ids.objective) {
                Some(Action::Start)
            } else {
                None
            };
            if let Some(action) = action {
                if let Err(error) = self.act(action, text) {
                    self.notice = error;
                    self.sync_chrome();
                }
                return;
            }
        }
        self.tree.dispatch(event, text);
        for message in self.tree.take_messages() {
            self.handle(message, text);
        }
    }
    fn handle(&mut self, message: Message, text: &mut TextStore) {
        if message.downcast_ref::<ButtonClicked>().is_some() {
            if let Some(action) = self
                .actions
                .iter()
                .find(|(id, _)| *id == message.source)
                .map(|(_, action)| action.clone())
                && let Err(error) = self.act(action, text)
            {
                self.notice = error;
            }
        } else if message.downcast_ref::<SelectionChanged>().is_some() {
            let selected = self
                .tree
                .get::<PopUpButton>(message.source)
                .map_or(0, PopUpButton::selected);
            if message.source == self.ids.scope {
                self.select_scope(selected);
            } else if message.source == self.ids.memory_scope {
                if selected == 0 {
                    self.memory_scope = Scope::Global;
                } else if let Some(project) = &self.project {
                    self.memory_scope = project.clone();
                } else {
                    self.notice =
                        "プロジェクト限定の記憶には、先にプロジェクトを選んでください".into();
                }
            }
        } else if message.downcast_ref::<CheckboxChanged>().is_some()
            && message.source == self.ids.notifications
        {
            self.settings_dirty = true;
            self.settings_saved = false;
        }
        self.sync_chrome();
    }
}

const NOT_GIT: &str = "変更の依頼には、Git リポジトリのプロジェクトを選んでください";

fn scope_description(scope: &Scope) -> String {
    match scope {
        Scope::Global => "すべての会話（個人）".into(),
        Scope::Project { root } => format!("このプロジェクト · {}", visible(root)),
    }
}

/// A run's artifact title, when it has one worth showing.
fn artifact_title(run: &ember::model::Run) -> Option<&str> {
    run.artifact
        .as_ref()
        .map(|artifact| artifact.title.as_str())
        .filter(|title| !title.trim().is_empty())
}

/// What a run's card is headed with: its artifact's title, else its objective.
fn run_title(run: &ember::model::Run) -> &str {
    artifact_title(run).unwrap_or(&run.objective)
}

/// `「title」`, with ` (id)` after it when another of `others` reads the same: how
/// a confirmation names what it deletes.
fn named<'a>(
    title: &str,
    id: &str,
    others: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> String {
    let line = |title: &str| excerpt(&title.split_whitespace().collect::<Vec<_>>().join(" "), 60);
    let shown = line(title);
    let shared = others
        .into_iter()
        .any(|(other_id, other)| other_id != id && line(other) == shown);
    if shared {
        format!("「{shown}」({})", excerpt(id, 24))
    } else {
        format!("「{shown}」")
    }
}

impl EmberScreen {
    fn run_name(&self, run: &ember::model::Run) -> String {
        named(
            run_title(run),
            &run.id,
            self.view
                .state
                .runs
                .iter()
                .map(|other| (other.id.as_str(), run_title(other))),
        )
    }

    fn memory_name(&self, memory: &MemoryEntry) -> String {
        named(
            &memory.text,
            &memory.id,
            self.view
                .state
                .memories
                .iter()
                .map(|other| (other.id.as_str(), other.text.as_str())),
        )
    }
}

fn excerpt(value: &str, limit: usize) -> String {
    let mut chars = value.chars();
    let prefix: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        format!("{}…", visible(&prefix))
    } else {
        visible(&prefix)
    }
}

fn visible(value: &str) -> String {
    let mut output = String::new();
    for character in value.chars() {
        if (character.is_control() && !matches!(character, '\n' | '\t'))
            || matches!(character,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{feff}')
        {
            output.push_str(&format!("[U+{:04X}]", character as u32));
        } else {
            output.push(character);
        }
    }
    output
}
