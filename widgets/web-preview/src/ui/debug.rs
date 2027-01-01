use std::borrow::Cow;
use std::rc::Rc;

use noa_gpui_core::style::{
    AlignItems, FlexDirection, JustifyContent, Rect as LayoutRect, Size as LayoutSize, length,
};
use noa_gpui_core::widgets::{
    ButtonClicked, CheckState, Checkbox, CheckboxChanged, ColumnAlign, Container, ControlSize,
    Label, PopUpButton, RowSelectionChanged, ScrollView, SearchField, SearchSubmitted, SegmentMode,
    SegmentedControl, SelectionChanged, SelectionMode, TableColumn, TableData, TableView,
    TextChanged, TextField, TextSubmitted, TextView, Tone, Truncation,
};
use noa_gpui_core::{Message, Style, UiTree, WidgetId};
use noa_gpui_text::TextStore;
use web_preview::model::{
    Colors, Connection, ConsoleEntry, ConsoleFilter, ConsoleSource, ElementInfo, Header, Level,
    Motion, NetworkEntry, NetworkFilter, ResponseBody, Target,
};
use web_preview::wire::Request;

use super::panel::{Action, BodyOnShow, Panel, UiState};
use super::toolbar::is_live;
use crate::appearance::{font, space};
use crate::chrome::controls::control_size;
use crate::chrome::emphasis::{Emphasis, button};
use crate::chrome::look::Look;
use crate::chrome::text::Text;

const VIEWS: [&str; 4] = ["コンソール", "ネットワーク", "要素", "表示"];
const LEVELS: [(&str, Option<Level>); 4] = [
    ("すべて", None),
    ("情報以上", Some(Level::Info)),
    ("警告以上", Some(Level::Warning)),
    ("エラーのみ", Some(Level::Error)),
];
const CONNECTIONS: [&str; Connection::ALL.len()] = ["通常の回線", "低速 4G", "3G", "オフライン"];
const COLORS: [&str; Colors::ALL.len()] = ["自動", "ライト", "ダーク"];
const MOTIONS: [&str; Motion::ALL.len()] = ["自動", "減らさない", "減らす"];
const ABOUT_THE_CONDITIONS: &str = "このタブのページに、システムの設定として伝えます。自動は、ブラウザの設定のままです。prefers-color-scheme や prefers-reduced-motion を使わないページの見た目は変わりません";
const BODY: usize = 1;
const FOCUS_RING: f32 = 3.0;
const INDENT: &str = "  ";
/// How many times longer than its text an indented body may be.
const MAX_GROWTH: usize = 4;
const FILTER_WIDTH: f32 = 180.0;
const ROW_HEIGHT: f32 = 40.0;
const DETAIL_HEIGHT: f32 = 190.0;
const SEQ: usize = usize::MAX;
const NONE_PASSES: &str = "絞り込みに合うものはありません";
const PENDING: &str = "通信中";

pub(super) trait Entry: Clone + PartialEq + 'static {
    type Filter: Default + PartialEq;

    const EMPTY: &'static str;
    const DETAIL_HEIGHT: f32 = DETAIL_HEIGHT;
    /// What the detail can be turned to. The first is `detail`, and the owner of the
    /// log writes the others.
    const SIDES: &'static [&'static str] = &[];

    fn columns() -> Vec<TableColumn>;
    fn seq(&self) -> u64;
    fn passes(&self, filter: &Self::Filter) -> bool;
    fn cell(&self, column: usize) -> Cow<'_, str>;
    fn beneath(&self, column: usize) -> Option<String>;
    fn tone(&self) -> Option<Tone>;
    fn detail(&self) -> String;
}

struct Rows<E>(Rc<[E]>);

impl<E: Entry> TableData for Rows<E> {
    fn row_count(&self) -> usize {
        self.0.len()
    }

    fn cell(&self, row: usize, column: usize) -> Cow<'_, str> {
        match column {
            SEQ => self.0[row].seq().to_string().into(),
            _ => self.0[row].cell(column),
        }
    }

    fn cell_detail(&self, row: usize, column: usize) -> Option<Cow<'_, str>> {
        self.0[row].beneath(column).map(Cow::from)
    }

    fn cell_dot(&self, row: usize, column: usize) -> Option<Tone> {
        (column == 0).then(|| self.0[row].tone()).flatten()
    }
}

pub(super) struct Log<E: Entry> {
    page: WidgetId,
    pub controls: WidgetId,
    pub search: WidgetId,
    count: WidgetId,
    pub table: WidgetId,
    empty: WidgetId,
    nothing: WidgetId,
    pub unfilter: WidgetId,
    sides: Option<WidgetId>,
    room: WidgetId,
    detail: WidgetId,
    all: Vec<E>,
    shown: Rc<[E]>,
    filter: E::Filter,
    filter_changed: bool,
    selected: Option<u64>,
    side: usize,
    written: String,
    detail_shown: String,
}

impl<E: Entry> Log<E> {
    pub fn build(tree: &mut UiTree, parent: WidgetId, name: &str) -> Self {
        let page = tree.insert(Some(parent), page());
        let controls = tree.insert(Some(page), controls());
        let search = tree.insert(Some(controls), SearchField::new("絞り込み", FILTER_WIDTH));
        tree.set_accessible_label(search, format!("{name}の絞り込み"));
        let shown: Rc<[E]> = Rc::new([]);
        let table = tree.insert(
            Some(page),
            TableView::new(E::columns(), Rows(shown.clone()))
                .selection_mode(SelectionMode::Single)
                .row_height(font(ROW_HEIGHT))
                .fill_height(),
        );
        tree.set_accessible_label(table, name);
        let empty = tree.insert(Some(page), nothing_to_list());
        let nothing = tree.insert(Some(empty), Text::Body.label(E::EMPTY).wrap(true));
        let unfilter = tree.insert(
            Some(empty),
            button("絞り込みを解除", Emphasis::Normal).control_size(ControlSize::Small),
        );
        let count = tree.insert(Some(page), Text::Note.label("").wrap(true));
        tree.set_hidden(table, true);
        tree.set_hidden(unfilter, true);
        tree.set_hidden(count, true);
        let sides = (!E::SIDES.is_empty()).then(|| {
            let row = tree.insert(Some(page), Container::row());
            let sides = tree.insert(
                Some(row),
                SegmentedControl::new(E::SIDES.iter().copied(), SegmentMode::SelectOne)
                    .control_size(control_size(ControlSize::Small)),
            );
            tree.set_accessible_label(sides, format!("選択した{name}の表示"));
            tree.set_hidden(row, true);
            sides
        });
        let room = tree.insert(Some(page), room_for_a_detail(font(E::DETAIL_HEIGHT)));
        tree.set_hidden(room, true);
        let detail = tree.insert(
            Some(room),
            TextView::new(font(E::DETAIL_HEIGHT))
                .read_only(true)
                .fill_height(),
        );
        tree.set_accessible_label(detail, format!("選択した{name}の詳細"));
        tree.set_hidden(detail, true);
        Self {
            page,
            controls,
            search,
            count,
            table,
            empty,
            nothing,
            unfilter,
            sides,
            room,
            detail,
            all: Vec::new(),
            shown,
            filter: E::Filter::default(),
            filter_changed: false,
            selected: None,
            side: 0,
            written: String::new(),
            detail_shown: String::new(),
        }
    }

    pub fn filter_by(&mut self, change: impl FnOnce(&mut E::Filter)) {
        change(&mut self.filter);
        self.filter_changed = true;
    }

    pub fn unfilter(&mut self, tree: &mut UiTree) {
        self.filter = E::Filter::default();
        self.filter_changed = true;
        tree.update::<SearchField, _>(self.search, |search, cx| search.set_text(cx, ""));
        tree.set_focus(Some(self.search));
    }

    pub fn sync(&mut self, tree: &mut UiTree, entries: &[E]) {
        if self.all == entries && !self.filter_changed {
            return;
        }
        self.all = entries.to_vec();
        self.filter_changed = false;
        let passing = entries.iter().filter(|entry| entry.passes(&self.filter));
        self.shown = passing.cloned().collect();
        if !self
            .all
            .iter()
            .any(|entry| Some(entry.seq()) == self.selected)
        {
            self.selected = None;
        }
        self.show_rows(tree);
        self.show_detail(tree);
        let (shown, all) = (self.shown.len(), self.all.len());
        let goes = if shown == 0 {
            self.table
        } else {
            self.unfilter
        };
        if tree.focused() == Some(goes) && !tree.is_hidden(self.controls) {
            tree.set_focus(Some(self.search));
        }
        tree.set_hidden(self.table, shown == 0);
        tree.set_hidden(self.empty, shown > 0);
        tree.set_hidden(self.unfilter, all == 0);
        tree.set_hidden(self.count, all == 0);
        let nothing = if all == 0 { E::EMPTY } else { NONE_PASSES };
        tree.update::<Label, _>(self.nothing, |label, cx| label.set_text(cx, nothing));
        let count = if shown == all {
            format!("{all} 件")
        } else {
            format!("{all} 件中 {shown} 件")
        };
        tree.update::<Label, _>(self.count, |label, cx| label.set_text(cx, count));
    }

    fn show_rows(&self, tree: &mut UiTree) {
        let selected = self.selected.and_then(|seq| self.row_of(seq));
        let rows = Rows(self.shown.clone());
        let last = self.shown.len().checked_sub(1);
        tree.update::<TableView, _>(self.table, |table, cx| {
            let follows = table.visible_rows().end >= table.row_count();
            table
                .set_data_keeping_selection(cx, rows, |rows, row| rows.cell(row, SEQ).into_owned());
            if table.selected_rows() != Vec::from_iter(selected) {
                table.select_rows(cx, selected);
            } else if let Some(last) = last
                && follows
            {
                table.scroll_to_row(cx, last);
            }
        });
    }

    fn row_of(&self, seq: u64) -> Option<usize> {
        self.shown.iter().position(|entry| entry.seq() == seq)
    }

    fn chosen(&self) -> Option<&E> {
        let row = self.selected.and_then(|seq| self.row_of(seq))?;
        Some(&self.shown[row])
    }

    /// Says what the side shows that is not the entry's own detail.
    fn write(&mut self, tree: &mut UiTree, text: String) {
        self.written = text;
        self.show_detail(tree);
    }

    fn show_detail(&mut self, tree: &mut UiTree) {
        let detail = self.chosen().map(|entry| match self.side {
            0 => entry.detail(),
            _ => self.written.clone(),
        });
        tree.set_hidden(self.detail, detail.is_none());
        tree.set_hidden(self.room, detail.is_none());
        if let Some(sides) = self.sides {
            if detail.is_none() && tree.focused() == Some(sides) {
                tree.set_focus(Some(self.search));
            }
            let row = tree.parent(sides).unwrap_or(sides);
            tree.set_hidden(row, detail.is_none());
        }
        let detail = detail.unwrap_or_default();
        if detail != self.detail_shown {
            show_text(tree, self.detail, &detail);
            self.detail_shown = detail;
        }
    }

    pub fn on_selection(&mut self, tree: &mut UiTree) {
        let row = tree
            .get::<TableView>(self.table)
            .and_then(|table| table.selected_rows().first().copied());
        self.selected = row.map(|row| self.shown[row].seq());
        self.show_detail(tree);
    }
}

fn show_text(tree: &mut UiTree, view: WidgetId, text: &str) {
    tree.update::<TextView, _>(view, |view, cx| {
        view.set_text(cx, text);
        view.select(cx, 0..0);
    });
}

fn page() -> Container {
    within_its_parent(space(8.0))
}

/// A column no higher than its parent has left, so that its last child is not cut off.
fn within_its_parent(gap: f32) -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize::length(0.0),
        gap: LayoutSize::length(gap),
        ..Style::default()
    })
}

/// The height a detail has unless the window is too low for it.
fn room_for_a_detail(height: f32) -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Column,
        flex_shrink: 1.0,
        flex_basis: length(height),
        min_size: LayoutSize::length(0.0),
        ..Style::default()
    })
}

fn nothing_to_list() -> Container {
    Container::column()
        .gap(space(12.0))
        .grow(1.0)
        .align_items(AlignItems::CENTER)
        .justify_content(JustifyContent::CENTER)
}

fn controls() -> Container {
    Container::wrapping_row(space(8.0), space(8.0)).align_items(AlignItems::CENTER)
}

pub(super) fn typed(message: &Message) -> Option<&String> {
    message
        .downcast_ref::<TextChanged>()
        .map(|TextChanged(text)| text)
        .or_else(|| {
            message
                .downcast_ref::<SearchSubmitted>()
                .map(|SearchSubmitted(text)| text)
        })
}

pub(super) fn wanted(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::Debug => "デバッグ",
        Level::Info => "情報",
        Level::Warning => "警告",
        Level::Error => "エラー",
    }
}

fn file_name(url: &str) -> &str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or(url)
}

fn path(url: &str) -> &str {
    let address = url.split_once("://").map_or(url, |(_, rest)| rest);
    match address.find('/') {
        Some(start) if start + 1 < address.len() => &address[start..],
        _ => address,
    }
}

fn place(entry: &ConsoleEntry, file: &str) -> String {
    let mut place = file.to_owned();
    for number in [entry.line, entry.column].into_iter().flatten() {
        place.push_str(&format!(":{number}"));
    }
    place
}

impl Entry for ConsoleEntry {
    type Filter = ConsoleFilter;

    const EMPTY: &'static str = "コンソールの出力はありません";

    fn columns() -> Vec<TableColumn> {
        vec![
            TableColumn::new("種類", font(84.0)),
            TableColumn::new("メッセージ", font(180.0)).flex(1.0),
        ]
    }

    fn seq(&self) -> u64 {
        self.seq
    }

    fn passes(&self, filter: &ConsoleFilter) -> bool {
        filter.matches(self)
    }

    fn cell(&self, column: usize) -> Cow<'_, str> {
        match column {
            0 => level_name(self.level).into(),
            _ => self.text.lines().next().unwrap_or_default().into(),
        }
    }

    fn beneath(&self, column: usize) -> Option<String> {
        let url = self.url.as_deref()?;
        (column == 1).then(|| place(self, file_name(url)))
    }

    fn tone(&self) -> Option<Tone> {
        match self.level {
            Level::Debug | Level::Info => None,
            Level::Warning => Some(Tone::Warning),
            Level::Error => Some(Tone::Critical),
        }
    }

    fn detail(&self) -> String {
        let source = match self.source {
            ConsoleSource::Console => "コンソール",
            ConsoleSource::Exception => "捕捉されなかった例外",
            ConsoleSource::Browser => "ブラウザ",
            ConsoleSource::Preview => "Web Preview",
        };
        let place = self.url.as_deref().map(|url| place(self, url));
        format!(
            "{}\n\n種類: {}（{source}）\n場所: {}",
            self.text,
            level_name(self.level),
            place.as_deref().unwrap_or("不明"),
        )
    }
}

fn duration(entry: &NetworkEntry) -> String {
    match entry.duration_ms {
        Some(ms) if ms >= 1_000.0 => format!("{:.1} 秒", ms / 1_000.0),
        Some(ms) => format!("{ms:.0} ms"),
        None => "—".into(),
    }
}

fn size(entry: &NetworkEntry) -> String {
    entry.size.map_or_else(|| "—".into(), size_of)
}

fn size_of(bytes: u64) -> String {
    const KIB: f64 = 1_024.0;
    match bytes as f64 / KIB {
        kib if kib < 1.0 => format!("{bytes} B"),
        kib if kib < KIB => format!("{kib:.1} KB"),
        kib => format!("{:.1} MB", kib / KIB),
    }
}

fn place_of<T: PartialEq>(chosen: T, all: &[T]) -> usize {
    let mut all = all.iter();
    all.position(|known| *known == chosen).unwrap_or_default()
}

/// What the side of the body says about a request, whatever became of its body.
fn told_of_the_body(entry: &NetworkEntry, body: Option<&BodyOnShow>, is_lost: bool) -> String {
    if !entry.has_an_answer() {
        return "応答を待っています。届くと応答の本文を表示します".into();
    }
    match body.filter(|body| body.seq == entry.seq) {
        Some(BodyOnShow {
            read: Some(Ok(body)),
            ..
        }) => written(body),
        Some(BodyOnShow {
            read: Some(Err(error)),
            ..
        }) => format!("応答の本文を読めませんでした\n\n{}", error.message),
        _ if is_lost => "接続が切れているため、応答の本文を読めません".into(),
        _ => "応答の本文を読み込んでいます".into(),
    }
}

fn written(body: &ResponseBody) -> String {
    let size = size_of(body.bytes);
    let Some(text) = &body.text else {
        let mime = body.mime.as_deref().filter(|mime| !mime.is_empty());
        let mime = mime.unwrap_or("種類不明");
        return format!("文字ではない応答のため、本文は表示しません（{mime}、{size}）");
    };
    if text.is_empty() {
        return "応答の本文は空です".into();
    }
    let mut told = String::new();
    if !body.is_finished {
        told.push_str("ページが最後まで読んでいない応答です。届いた分を表示しています\n");
    }
    if body.is_cut {
        told.push_str(&format!("全体（{size}）のうち、先頭だけを表示しています\n"));
    }
    if body.is_redacted {
        told.push_str("機密の可能性がある値は [非表示] に置き換えています\n");
    }
    if !told.is_empty() {
        told.push('\n');
    }
    told + &laid_out(text)
}

/// JSON that was sent on one line, with a line for each value. It may end anywhere,
/// as a body that was cut does, and anything else stays as it was sent.
fn laid_out(text: &str) -> Cow<'_, str> {
    let sent = text.trim();
    if !sent.starts_with(['{', '[']) || sent.contains('\n') {
        return text.into();
    }
    let mut laid = String::new();
    let mut depth = 0_usize;
    let mut chars = sent.chars().peekable();
    let (mut is_quoted, mut is_escaped) = (false, false);
    while let Some(char) = chars.next() {
        if laid.len() > sent.len() * MAX_GROWTH {
            return text.into();
        }
        if is_quoted {
            laid.push(char);
            is_quoted = is_escaped || char != '"';
            is_escaped = !is_escaped && char == '\\';
            continue;
        }
        let begins_a_line = match char {
            '"' => {
                is_quoted = true;
                laid.push(char);
                false
            }
            ':' => {
                laid.push_str(": ");
                false
            }
            ',' => {
                laid.push(char);
                true
            }
            '{' | '[' => {
                laid.push(char);
                while chars.next_if(|next| next.is_whitespace()).is_some() {}
                match chars.next_if(|next| matches!(next, '}' | ']')) {
                    Some(end) => {
                        laid.push(end);
                        false
                    }
                    None => {
                        depth += 1;
                        true
                    }
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                laid.push('\n');
                laid.push_str(&INDENT.repeat(depth));
                laid.push(char);
                false
            }
            char if char.is_whitespace() => false,
            char => {
                laid.push(char);
                false
            }
        };
        if begins_a_line {
            laid.push('\n');
            laid.push_str(&INDENT.repeat(depth));
        }
    }
    laid.into()
}

fn status(entry: &NetworkEntry) -> String {
    match (entry.status, &entry.failure) {
        (Some(status), _) => status.to_string(),
        (None, Some(_)) => "失敗".into(),
        (None, None) if entry.duration_ms.is_none() => PENDING.into(),
        (None, None) => "—".into(),
    }
}

fn listed(title: &str, headers: &[Header]) -> String {
    if headers.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = headers
        .iter()
        .map(|header| format!("{}: {}", header.name, header.value))
        .collect();
    format!("\n\n{title}\n{}", lines.join("\n"))
}

impl Entry for NetworkEntry {
    type Filter = NetworkFilter;

    const EMPTY: &'static str = "通信はありません";
    const SIDES: &'static [&'static str] = &["概要", "応答の本文"];

    fn columns() -> Vec<TableColumn> {
        vec![
            TableColumn::new("状態", font(72.0)),
            TableColumn::new("アドレス", font(132.0))
                .flex(1.0)
                .truncation(Truncation::Middle),
            TableColumn::new("時間", font(66.0)).align(ColumnAlign::Trailing),
            TableColumn::new("サイズ", font(70.0)).align(ColumnAlign::Trailing),
        ]
    }

    fn seq(&self) -> u64 {
        self.seq
    }

    fn passes(&self, filter: &NetworkFilter) -> bool {
        filter.matches(self)
    }

    fn cell(&self, column: usize) -> Cow<'_, str> {
        match column {
            0 => status(self).into(),
            1 => path(&self.url).into(),
            2 => duration(self).into(),
            _ => size(self).into(),
        }
    }

    fn beneath(&self, column: usize) -> Option<String> {
        (column == 1).then(|| {
            let mut about = format!("{} · {}", self.method, self.kind);
            if let Some(failure) = &self.failure {
                about.push_str(&format!(" · {failure}"));
            }
            about
        })
    }

    fn tone(&self) -> Option<Tone> {
        let failures = NetworkFilter {
            failed_only: true,
            ..NetworkFilter::default()
        };
        failures.matches(self).then_some(Tone::Critical)
    }

    fn detail(&self) -> String {
        let mut detail = format!("{} {}\n\n状態: {}", self.method, self.url, status(self));
        if let Some(failure) = &self.failure {
            detail.push_str(&format!("\n失敗の原因: {failure}"));
        }
        detail.push_str(&format!(
            "\n種類: {}（{}）\n時間: {}\nサイズ: {}",
            self.kind,
            self.mime.as_deref().unwrap_or("MIME タイプ不明"),
            duration(self),
            size(self),
        ));
        detail.push_str(&listed("要求ヘッダー", &self.request_headers));
        detail.push_str(&listed("応答ヘッダー", &self.response_headers));
        detail
    }
}

struct Inspector {
    page: WidgetId,
    selector: WidgetId,
    inspect: WidgetId,
    hint: WidgetId,
    detail: WidgetId,
    shown: Option<ElementInfo>,
}

impl Inspector {
    fn build(tree: &mut UiTree, parent: WidgetId) -> Self {
        let page = tree.insert(Some(parent), page());
        let controls = tree.insert(Some(page), controls());
        let selector = tree.insert(
            Some(controls),
            TextField::new("CSS セレクター（例: #buy）", FILTER_WIDTH + 40.0),
        );
        tree.set_accessible_label(selector, "調べる要素の CSS セレクター");
        let inspect = tree.insert(
            Some(controls),
            button("調べる", Emphasis::Normal).control_size(ControlSize::Small),
        );
        let hint = tree.insert(
            Some(page),
            Text::Note
                .label("CSS セレクターを入力すると、最初に一致した要素の位置とスタイルを表示します")
                .wrap(true),
        );
        let detail = tree.insert(
            Some(page),
            TextView::new(font(DETAIL_HEIGHT))
                .read_only(true)
                .fill_height(),
        );
        tree.set_accessible_label(detail, "要素の詳細");
        tree.set_hidden(detail, true);
        Self {
            page,
            selector,
            inspect,
            hint,
            detail,
            shown: None,
        }
    }

    fn sync(&mut self, tree: &mut UiTree, element: Option<&ElementInfo>) {
        if self.shown.as_ref() == element {
            return;
        }
        self.shown = element.cloned();
        tree.set_hidden(self.hint, element.is_some());
        tree.set_hidden(self.detail, element.is_none());
        show_text(
            tree,
            self.detail,
            &element.map(about_element).unwrap_or_default(),
        );
    }

    fn handle(&self, message: &Message, tree: &UiTree) -> Option<Action> {
        let asks = (message.source == self.inspect
            && message.downcast_ref::<ButtonClicked>().is_some())
            || (message.source == self.selector
                && message.downcast_ref::<TextSubmitted>().is_some());
        if !asks {
            return None;
        }
        let selector = wanted(tree.get::<TextField>(self.selector)?.text())?;
        Some(Action::Request(Request::Inspect {
            target: Target::Selector(selector),
        }))
    }
}

/// The system settings that the page is told.
struct Conditions {
    page: WidgetId,
    colors: WidgetId,
    motion: WidgetId,
}

impl Conditions {
    fn build(tree: &mut UiTree, parent: WidgetId) -> Self {
        let page = tree.insert(
            Some(parent),
            ScrollView::new(Style {
                flex_direction: FlexDirection::Column,
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: length(0.0),
                min_size: LayoutSize::length(0.0),
                gap: LayoutSize::length(space(8.0)),
                // What scrolls is clipped: the ring of a focused choice needs its room.
                padding: LayoutRect::length(FOCUS_RING),
                margin: LayoutRect {
                    left: length(-FOCUS_RING),
                    right: length(-FOCUS_RING),
                    ..LayoutRect::zero()
                },
                ..Style::default()
            }),
        );
        let choice = |tree: &mut UiTree, name: &str, ways: [&'static str; 3]| {
            let group = tree.insert(Some(page), Container::column().gap(space(6.0)));
            tree.insert(Some(group), Text::Body.label(name));
            let row = tree.insert(Some(group), Container::row());
            let choice = tree.insert(
                Some(row),
                SegmentedControl::new(ways, SegmentMode::SelectOne)
                    .control_size(control_size(ControlSize::Small)),
            );
            tree.set_accessible_label(choice, name);
            choice
        };
        let colors = choice(tree, "配色", COLORS);
        let motion = choice(tree, "動きを減らす設定", MOTIONS);
        tree.insert(
            Some(page),
            Text::Note.label(ABOUT_THE_CONDITIONS).wrap(true),
        );
        Self {
            page,
            colors,
            motion,
        }
    }

    fn sync(&self, tree: &mut UiTree, state: &UiState) {
        let shown = state.appearance();
        for (choice, place) in [
            (self.colors, place_of(shown.colors, &Colors::ALL)),
            (self.motion, place_of(shown.motion, &Motion::ALL)),
        ] {
            tree.update::<SegmentedControl, _>(choice, |choice, cx| {
                if !choice.selected()[place] {
                    choice.set_selected(cx, &[place]);
                }
            });
            tree.set_enabled(choice, is_live(state));
        }
    }

    fn choose(&self, source: WidgetId, place: usize, state: &UiState) -> Option<Action> {
        let shown = state.appearance();
        let (colors, motion) = if source == self.colors {
            (Some(Colors::ALL[place]), None)
        } else if source == self.motion {
            (None, Some(Motion::ALL[place]))
        } else {
            return None;
        };
        let is_another = shown.with(colors, motion) != shown;
        is_another.then_some(Action::Request(Request::SetAppearance { colors, motion }))
    }
}

fn about_element(element: &ElementInfo) -> String {
    let rect = element.rect;
    let styles: Vec<String> = element
        .styles
        .iter()
        .map(|(name, value)| format!("{name}: {value}"))
        .collect();
    format!(
        "{}\n\n要素: <{}>\n文字: {}\n位置: 左 {:.0}、上 {:.0}\n大きさ: {:.0} × {:.0} CSS px\n\nスタイル\n{}\n\nHTML\n{}",
        element.selector,
        element.tag,
        element.text,
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        styles.join("\n"),
        element.html,
    )
}

/// How many errors and failed requests the panel holds, whichever view is on show.
fn troubles(state: &UiState) -> String {
    let is_an_error = |entry: &&ConsoleEntry| entry.level == Level::Error;
    let errors = state.console.iter().filter(is_an_error).count();
    let failed = state.network.iter().filter(|entry| entry.tone().is_some());
    let counts = [
        ("コンソールのエラー", errors),
        ("失敗した通信", failed.count()),
    ];
    let told = counts.into_iter().filter(|(_, count)| *count > 0);
    let told: Vec<String> = told.map(|(what, n)| format!("{what} {n} 件")).collect();
    told.join("、")
}

pub(crate) struct DebugPanel {
    troubles: WidgetId,
    views: WidgetId,
    console: Log<ConsoleEntry>,
    level: WidgetId,
    network: Log<NetworkEntry>,
    failed_only: WidgetId,
    connection: WidgetId,
    inspector: Inspector,
    conditions: Conditions,
}

impl DebugPanel {
    /// The request whose body is on show, and whether it has ended.
    pub fn wants_the_body_of(&self) -> Option<(u64, bool)> {
        let chosen = self.network.chosen()?;
        let is_on_show = self.network.side == BODY && chosen.has_an_answer();
        is_on_show.then_some((chosen.seq, chosen.is_finished()))
    }

    #[cfg(test)]
    pub fn choose_the_body_of(&mut self, tree: &mut UiTree, row: usize) {
        self.network.side = BODY;
        let table = self.network.table;
        tree.update::<TableView, _>(table, |table, cx| table.select_rows(cx, [row]));
        self.network.on_selection(tree);
    }

    fn write_the_body(&mut self, tree: &mut UiTree, state: &UiState) {
        if self.network.side != BODY {
            return;
        }
        let chosen = self.network.chosen();
        let is_lost = state.lost.is_some();
        let told = chosen.map(|entry| told_of_the_body(entry, state.body.as_ref(), is_lost));
        self.network.write(tree, told.unwrap_or_default());
    }

    fn show_view(&self, tree: &mut UiTree, view: usize) {
        let pages = [
            self.console.page,
            self.network.page,
            self.inspector.page,
            self.conditions.page,
        ];
        for (index, page) in pages.into_iter().enumerate() {
            tree.set_hidden(page, index != view);
        }
    }
}

impl Panel for DebugPanel {
    fn build(tree: &mut UiTree, parent: WidgetId, _state: &UiState) -> Self {
        let root = tree.insert(
            Some(parent),
            within_its_parent(space(10.0))
                .padding(space(12.0))
                .clip(true),
        );
        let switch = tree.insert(Some(root), Container::row());
        let views = tree.insert(
            Some(switch),
            SegmentedControl::new(VIEWS, SegmentMode::SelectOne)
                .control_size(control_size(ControlSize::Small)),
        );
        tree.set_accessible_label(views, "デバッグの表示");

        let troubles = tree.insert(Some(root), Text::Note.label("").wrap(true));
        tree.set_hidden(troubles, true);

        let console = Log::<ConsoleEntry>::build(tree, root, VIEWS[0]);
        let level = tree.insert(
            Some(console.controls),
            PopUpButton::new(LEVELS.map(|(name, _)| name))
                .control_size(control_size(ControlSize::Small)),
        );
        tree.set_accessible_label(level, "表示するレベル");

        let network = Log::<NetworkEntry>::build(tree, root, VIEWS[1]);
        let failed_only = tree.insert(
            Some(network.controls),
            Checkbox::new("失敗のみ").control_size(control_size(ControlSize::Small)),
        );
        let connection = tree.insert(
            Some(network.controls),
            PopUpButton::new(CONNECTIONS).control_size(control_size(ControlSize::Small)),
        );
        tree.set_accessible_label(connection, "再現する回線");

        let panel = Self {
            troubles,
            views,
            console,
            level,
            network,
            failed_only,
            connection,
            inspector: Inspector::build(tree, root),
            conditions: Conditions::build(tree, root),
        };
        panel.show_view(tree, 0);
        panel
    }

    fn sync(&mut self, tree: &mut UiTree, _text: &mut TextStore, state: &UiState) {
        let troubles = troubles(state);
        tree.set_hidden(self.troubles, troubles.is_empty());
        let ink = Look::new(Tone::Critical, "").ink(tree.theme());
        tree.update::<Label, _>(self.troubles, |label, cx| {
            label.set_color(cx, ink);
            label.set_text(cx, troubles);
        });
        self.console.sync(tree, &state.console);
        self.network.sync(tree, &state.network);
        self.write_the_body(tree, state);
        let connection = place_of(state.connection(), &Connection::ALL);
        tree.update::<PopUpButton, _>(self.connection, |popup, cx| {
            popup.set_selected(cx, connection);
        });
        tree.set_enabled(self.connection, is_live(state));
        self.inspector.sync(tree, state.element.as_ref());
        self.conditions.sync(tree, state);
    }

    fn handle(&mut self, message: &Message, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        let source = message.source;
        if message.downcast_ref::<ButtonClicked>().is_some() {
            if source == self.console.unfilter {
                self.console.unfilter(tree);
                tree.update::<PopUpButton, _>(self.level, |level, cx| level.set_selected(cx, 0));
            } else if source == self.network.unfilter {
                self.network.unfilter(tree);
                tree.update::<Checkbox, _>(self.failed_only, |failed_only, cx| {
                    failed_only.set_state(cx, CheckState::Off);
                });
            }
        } else if let Some(&SelectionChanged(chosen)) = message.downcast_ref::<SelectionChanged>() {
            if source == self.views {
                self.show_view(tree, chosen);
            } else if source == self.level {
                self.console
                    .filter_by(|filter| filter.min_level = LEVELS[chosen].1);
            } else if source == self.connection {
                let connection = Connection::ALL[chosen];
                if connection != state.connection() {
                    let change = Request::SetConnection { connection };
                    return vec![Action::Request(change)];
                }
            } else if Some(source) == self.network.sides {
                self.network.side = chosen;
                self.network.show_detail(tree);
                self.write_the_body(tree, state);
            } else {
                let change = self.conditions.choose(source, chosen, state);
                return change.into_iter().collect();
            }
        } else if let Some(&CheckboxChanged(checked)) = message.downcast_ref::<CheckboxChanged>() {
            if source == self.failed_only {
                self.network
                    .filter_by(|filter| filter.failed_only = checked == CheckState::On);
            }
        } else if message.downcast_ref::<RowSelectionChanged>().is_some() {
            if source == self.console.table {
                self.console.on_selection(tree);
            } else if source == self.network.table {
                self.network.on_selection(tree);
            }
        } else if let Some(text) = typed(message) {
            if source == self.console.search {
                self.console.filter_by(|filter| filter.text = wanted(text));
            } else if source == self.network.search {
                self.network.filter_by(|filter| filter.text = wanted(text));
            }
        }
        self.inspector.handle(message, tree).into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use noa_gpui_core::style::percent;
    use noa_gpui_core::{Event, Key};
    use noa_gpui_scene::Size;
    use web_preview::error::{Error, ErrorCode};
    use web_preview::model::{Appearance, CssRect, Feedback};

    use super::super::panel::{Asked, Mode};
    use super::*;

    struct Bench {
        tree: UiTree,
        text: TextStore,
        panel: DebugPanel,
        state: UiState,
    }

    impl Bench {
        fn new() -> Self {
            let mut tree = UiTree::new();
            let mut style = Style::default();
            style.size.width = percent(1.0);
            style.size.height = percent(1.0);
            style.flex_direction = FlexDirection::Column;
            let window = tree.insert(None, Container::new(style));
            let state = UiState {
                far_host: None,
                carried: None,
                view: None,
                lost: None,
                mode: Mode::Browse,
                demo: false,
                can_show_pages: true,
                console: vec![
                    console(1, Level::Debug, "cache hit"),
                    console(2, Level::Info, "loaded"),
                    console(3, Level::Warning, "slow image"),
                    console(4, Level::Error, "TypeError"),
                ],
                network: vec![
                    network(1, "/items", Some(200), None),
                    network(2, "/api", Some(500), None),
                    network(3, "/gone", None, Some("net::ERR_FAILED")),
                ],
                element: None,
                steps: Default::default(),
                feedback: Feedback::default(),
                prompt: None,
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
                wake: Arc::new(|| {}),
            };
            let panel = DebugPanel::build(&mut tree, window, &state);
            let mut bench = Self {
                tree,
                text: TextStore::new(Default::default()),
                panel,
                state,
            };
            bench.sync();
            bench
        }

        fn sync(&mut self) {
            self.panel.sync(&mut self.tree, &mut self.text, &self.state);
            self.tree.prepare(Size::new(400.0, 700.0), &mut self.text);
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

        fn key(&mut self, to: WidgetId, key: Key) -> Vec<Action> {
            let modifiers = Default::default();
            self.input(to, Event::KeyDown { key, modifiers })
        }

        fn show(&mut self, view: usize) {
            for _ in 0..view {
                self.key(self.panel.views, Key::ArrowRight);
            }
            self.key(self.panel.views, Key::Space);
        }

        fn view_text(&self, view: WidgetId) -> &str {
            assert!(!self.tree.is_hidden(view));
            self.tree.get::<TextView>(view).unwrap().text()
        }
    }

    fn console(seq: u64, level: Level, text: &str) -> ConsoleEntry {
        ConsoleEntry {
            seq,
            level,
            source: ConsoleSource::Console,
            text: text.into(),
            url: Some("http://localhost:3000/assets/app.js?v=1".into()),
            line: Some(72),
            column: Some(21),
            at_ms: 0,
        }
    }

    fn network(seq: u64, path: &str, status: Option<u16>, failure: Option<&str>) -> NetworkEntry {
        NetworkEntry {
            seq,
            method: "POST".into(),
            url: format!("http://localhost:3000{path}"),
            kind: "Fetch".into(),
            status,
            mime: None,
            started_ms: 0,
            duration_ms: Some(12.4),
            size: Some(2_048),
            failure: failure.map(str::to_owned),
            request_headers: vec![Header {
                name: "Accept".into(),
                value: "*/*".into(),
            }],
            response_headers: Vec::new(),
        }
    }

    fn seqs<E: Entry>(log: &Log<E>) -> Vec<u64> {
        log.shown.iter().map(Entry::seq).collect()
    }

    fn selected_rows<E: Entry>(bench: &Bench, log: &Log<E>) -> Vec<usize> {
        let table = bench.tree.get::<TableView>(log.table).unwrap();
        table.selected_rows()
    }

    #[test]
    fn a_view_is_shown_one_at_a_time() {
        let mut bench = Bench::new();
        let pages = [
            bench.panel.console.page,
            bench.panel.network.page,
            bench.panel.inspector.page,
        ];
        let shown = |bench: &Bench| pages.map(|page| !bench.tree.is_hidden(page));
        assert_eq!(shown(&bench), [true, false, false]);
        bench.show(1);
        assert_eq!(shown(&bench), [false, true, false]);
    }

    #[test]
    fn the_console_is_filtered_by_text_and_by_level() {
        let mut bench = Bench::new();
        assert_eq!(seqs(&bench.panel.console), [1, 2, 3, 4]);
        let level = bench.panel.level;
        for expected in [vec![2, 3, 4], vec![3, 4], vec![4]] {
            bench.key(level, Key::ArrowDown);
            assert_eq!(seqs(&bench.panel.console), expected);
        }
        for _ in 0..3 {
            bench.key(level, Key::ArrowUp);
        }
        let search = bench.panel.console.search;
        bench.input(search, Event::Text("TYPE".into()));
        assert_eq!(seqs(&bench.panel.console), [4]);
        let count = bench.tree.get::<Label>(bench.panel.console.count).unwrap();
        assert_eq!(count.text(), "4 件中 1 件");
    }

    #[test]
    fn a_filter_that_nothing_passes_is_undone_from_where_the_rows_were() {
        let mut bench = Bench::new();
        let level = bench.panel.level;
        for _ in 0..3 {
            bench.key(level, Key::ArrowDown);
        }
        let search = bench.panel.console.search;
        bench.input(search, Event::Text("zzz".into()));
        let log = &bench.panel.console;
        let (table, unfilter) = (log.table, log.unfilter);
        assert!(bench.tree.is_hidden(table) && !bench.tree.is_hidden(unfilter));

        bench.key(unfilter, Key::Space);
        assert_eq!(seqs(&bench.panel.console), [1, 2, 3, 4]);
        assert!(!bench.tree.is_hidden(table));
        assert_eq!(bench.tree.focused(), Some(search));
        assert_eq!(bench.tree.get::<SearchField>(search).unwrap().text(), "");
        let level = bench.tree.get::<PopUpButton>(level).unwrap();
        assert_eq!(level.selected(), 0);
    }

    #[test]
    fn the_keyboard_goes_to_the_filter_when_the_rows_under_it_go() {
        let mut bench = Bench::new();
        let (table, search) = (bench.panel.console.table, bench.panel.console.search);
        bench.key(table, Key::ArrowDown);
        assert_eq!(bench.tree.focused(), Some(table));
        bench.state.console.clear();
        bench.sync();
        assert!(bench.tree.is_hidden(table));
        assert_eq!(bench.tree.focused(), Some(search));
    }

    #[test]
    fn requests_are_filtered_by_text_and_by_failure() {
        let mut bench = Bench::new();
        bench.show(1);
        bench.key(bench.panel.failed_only, Key::Space);
        assert_eq!(seqs(&bench.panel.network), [2, 3]);
        bench.input(bench.panel.network.search, Event::Text("gone".into()));
        assert_eq!(seqs(&bench.panel.network), [3]);
        bench.key(bench.panel.failed_only, Key::Space);
        assert_eq!(seqs(&bench.panel.network), [3]);
    }

    #[test]
    fn a_row_keeps_its_selection_when_new_entries_arrive() {
        let mut bench = Bench::new();
        let table = bench.panel.console.table;
        bench.key(table, Key::ArrowDown);
        bench.key(table, Key::ArrowDown);
        assert_eq!(bench.panel.console.selected, Some(2));

        bench.state.console.remove(0);
        bench.state.console.push(console(5, Level::Info, "later"));
        bench.sync();
        assert_eq!(selected_rows(&bench, &bench.panel.console), [0]);
        assert!(
            bench
                .view_text(bench.panel.console.detail)
                .starts_with("loaded")
        );

        bench.state.console.remove(0);
        bench.sync();
        assert_eq!(bench.panel.console.selected, None);
        assert!(selected_rows(&bench, &bench.panel.console).is_empty());
        assert!(bench.tree.is_hidden(bench.panel.console.detail));
    }

    #[test]
    fn a_selection_returns_with_its_row_when_the_filter_is_cleared() {
        let mut bench = Bench::new();
        let (table, search) = (bench.panel.console.table, bench.panel.console.search);
        bench.key(table, Key::ArrowDown);
        bench.input(search, Event::Text("T".into()));
        bench.input(search, Event::Text("y".into()));
        assert!(bench.tree.is_hidden(bench.panel.console.detail));
        bench.key(search, Key::Backspace);
        bench.key(search, Key::Backspace);
        assert_eq!(selected_rows(&bench, &bench.panel.console), [0]);
        assert!(!bench.tree.is_hidden(bench.panel.console.detail));
    }

    #[test]
    fn an_unfinished_request_changes_in_place_under_its_selection() {
        let mut bench = Bench::new();
        bench.state.network[0].status = None;
        bench.state.network[0].duration_ms = None;
        bench.sync();
        bench.show(1);
        bench.key(bench.panel.network.table, Key::ArrowDown);
        let detail = bench.panel.network.detail;
        assert!(bench.view_text(detail).contains("状態: 通信中"));
        bench.state.network[0] = network(1, "/items", Some(204), None);
        bench.sync();
        assert!(bench.view_text(detail).contains("状態: 204"));
        assert_eq!(selected_rows(&bench, &bench.panel.network), [0]);
    }

    #[test]
    fn an_entry_tells_its_place_and_a_request_everything_known_about_it() {
        let entry = console(1, Level::Error, "TypeError\n  at run");
        assert_eq!(entry.cell(1), "TypeError");
        assert_eq!(entry.beneath(1).as_deref(), Some("app.js:72:21"));
        assert!(entry.detail().contains("app.js?v=1:72:21"));

        let failed = network(3, "/gone?page=2", None, Some("net::ERR_FAILED"));
        assert_eq!(failed.cell(0), "失敗");
        assert_eq!(failed.cell(1), "/gone?page=2");
        assert_eq!(failed.cell(2), "12 ms");
        assert_eq!(failed.cell(3), "2.0 KB");
        assert_eq!(
            failed.beneath(1).as_deref(),
            Some("POST · Fetch · net::ERR_FAILED")
        );
        let detail = failed.detail();
        for told in [
            "POST http://localhost:3000/gone?page=2",
            "失敗の原因: net::ERR_FAILED",
            "要求ヘッダー\nAccept: */*",
        ] {
            assert!(detail.contains(told), "{told} in {detail}");
        }
    }

    fn body(seq: u64, text: Option<&str>) -> BodyOnShow {
        let read = ResponseBody {
            seq,
            method: "POST".into(),
            url: "http://localhost:3000/api".into(),
            status: Some(500),
            mime: Some("application/json".into()),
            text: text.map(str::to_owned),
            bytes: 2_048,
            is_finished: true,
            is_cut: false,
            is_redacted: false,
        };
        BodyOnShow {
            seq,
            is_finished: true,
            read: Some(Ok(read)),
        }
    }

    fn turn_to_the_body(bench: &mut Bench) {
        let sides = bench.panel.network.sides.unwrap();
        bench.key(sides, Key::ArrowRight);
        bench.key(sides, Key::Space);
    }

    #[test]
    fn the_body_of_the_chosen_request_is_wanted_only_while_it_is_on_show() {
        let mut bench = Bench::new();
        bench.state.network[2].duration_ms = None;
        bench.state.network[2].failure = None;
        bench.state.network[1].duration_ms = None;
        bench.sync();
        bench.show(1);
        let sides = bench.panel.network.sides.unwrap();
        let row = bench.tree.parent(sides).unwrap();
        assert!(bench.tree.is_hidden(row));
        let table = bench.panel.network.table;
        bench.key(table, Key::ArrowDown);
        assert!(!bench.tree.is_hidden(row));
        assert_eq!(bench.panel.wants_the_body_of(), None);

        turn_to_the_body(&mut bench);
        assert_eq!(bench.panel.wants_the_body_of(), Some((1, true)));
        let detail = bench.panel.network.detail;
        assert_eq!(bench.view_text(detail), "応答の本文を読み込んでいます");

        bench.state.body = Some(body(1, Some("first")));
        bench.sync();
        assert_eq!(bench.view_text(detail), "first");
        bench.key(table, Key::ArrowDown);
        assert_eq!(bench.panel.wants_the_body_of(), Some((2, false)));
        assert_eq!(bench.view_text(detail), "応答の本文を読み込んでいます");

        bench.key(table, Key::ArrowDown);
        assert_eq!(bench.panel.wants_the_body_of(), None);
        assert!(bench.view_text(detail).starts_with("応答を待っています"));

        bench.key(bench.panel.failed_only, Key::Space);
        assert_eq!(bench.panel.wants_the_body_of(), None);
        assert!(bench.tree.is_hidden(row) && bench.tree.is_hidden(detail));
    }

    #[test]
    fn the_keyboard_goes_to_the_filter_when_the_request_beside_its_sides_goes() {
        let mut bench = Bench::new();
        bench.show(1);
        bench.key(bench.panel.network.table, Key::ArrowDown);
        turn_to_the_body(&mut bench);
        assert_eq!(bench.tree.focused(), bench.panel.network.sides);
        bench.state.network.remove(0);
        bench.sync();
        assert_eq!(bench.tree.focused(), Some(bench.panel.network.search));
    }

    #[test]
    fn a_detail_ends_inside_a_window_that_is_too_low_for_all_of_it() {
        let mut bench = Bench::new();
        bench.show(1);
        bench.key(bench.panel.network.table, Key::ArrowDown);
        turn_to_the_body(&mut bench);
        let detail = bench.panel.network.detail;
        for (height, expected) in [(700.0, Some(font(DETAIL_HEIGHT))), (330.0, None)] {
            let size = Size::new(560.0, height);
            bench.tree.prepare(size, &mut bench.text);
            let place = bench.tree.window_rect(detail).unwrap();
            assert!(place.y + place.height <= height, "{place:?} in {height}");
            assert!(place.height > 40.0, "{place:?} in {height}");
            assert!(
                expected.is_none_or(|expected| place.height == expected),
                "{place:?}"
            );
        }
    }

    #[test]
    fn a_body_tells_what_is_missing_or_hidden_in_it() {
        let entry = network(1, "/api", Some(500), None);
        let told = |body: &BodyOnShow| told_of_the_body(&entry, Some(body), false);
        assert_eq!(told(&body(1, Some(""))), "応答の本文は空です");
        let picture = told(&body(1, None));
        assert!(picture.contains("application/json、2.0 KB"), "{picture}");

        let mut part = body(1, Some(r#"{"token":"[非表示]","list":[1"#));
        if let Some(Ok(read)) = &mut part.read {
            (read.is_cut, read.is_redacted, read.is_finished) = (true, true, false);
        }
        let told_of_a_part = told(&part);
        for line in [
            "ページが最後まで読んでいない応答です。届いた分を表示しています",
            "全体（2.0 KB）のうち、先頭だけを表示しています",
            "機密の可能性がある値は [非表示] に置き換えています",
            "  \"token\": \"[非表示]\",",
        ] {
            assert!(
                told_of_a_part.lines().any(|told| told == line),
                "{told_of_a_part}"
            );
        }

        let error = Error::new(ErrorCode::NotFound, "本文は残っていません");
        let refused = BodyOnShow {
            seq: 1,
            is_finished: true,
            read: Some(Err(error)),
        };
        assert_eq!(
            told(&refused),
            "応答の本文を読めませんでした\n\n本文は残っていません"
        );
        let lost = told_of_the_body(&entry, None, true);
        assert!(lost.contains("接続が切れている"), "{lost}");
    }

    #[test]
    fn json_on_one_line_is_laid_out_and_nothing_else_is_changed() {
        assert_eq!(
            laid_out(r#"{"a":[1,"x, {\"y\"}: z"], "b":{},"c":[ ]}"#),
            "{\n  \"a\": [\n    1,\n    \"x, {\\\"y\\\"}: z\"\n  ],\n  \"b\": {},\n  \"c\": []\n}"
        );
        assert_eq!(
            laid_out(r#"{"a":{"b":"cu"#),
            "{\n  \"a\": {\n    \"b\": \"cu"
        );
        let deep = "[".repeat(60_000);
        for text in ["<p>{\"a\":1}</p>", "{\n\"a\":1}", "plain, text", "", &deep] {
            assert_eq!(laid_out(text), text);
        }
        assert_eq!(laid_out("}]"), "}]");
    }

    #[test]
    fn the_connection_follows_the_tab_and_is_changed_only_while_the_page_is_there() {
        let mut bench = Bench::new();
        bench.show(1);
        let popup = bench.panel.connection;
        assert!(!bench.tree.is_enabled(popup));
        let view = |connection| web_preview::model::SessionView {
            connection,
            ..super::super::tests::plain_view()
        };
        bench.state.view = Some(view(Connection::Online));
        bench.sync();
        assert!(bench.tree.is_enabled(popup));
        let asked = Action::Request(Request::SetConnection {
            connection: Connection::Slow4g,
        });
        assert_eq!(bench.key(popup, Key::ArrowDown), [asked]);
        let selected = |bench: &Bench| {
            let popup = bench.tree.get::<PopUpButton>(popup).unwrap();
            popup.selected()
        };
        // Nothing answered here, so the choice did not hold.
        assert_eq!(selected(&bench), 0);
        bench.state.view = Some(view(Connection::Offline));
        bench.sync();
        assert_eq!(selected(&bench), 3);
        for connection in Connection::ALL {
            assert_eq!(
                Connection::ALL[place_of(connection, &Connection::ALL)],
                connection
            );
        }
    }

    #[test]
    fn the_conditions_follow_the_tab_and_are_changed_one_at_a_time() {
        let mut bench = Bench::new();
        bench.show(3);
        assert!(!bench.tree.is_hidden(bench.panel.conditions.page));
        assert!(bench.tree.is_hidden(bench.panel.console.page));
        let (colors, motion) = (bench.panel.conditions.colors, bench.panel.conditions.motion);
        assert!(!bench.tree.is_enabled(colors) && !bench.tree.is_enabled(motion));
        let appearance = Appearance {
            colors: Colors::Dark,
            motion: Motion::Auto,
        };
        bench.state.view = Some(web_preview::model::SessionView {
            appearance,
            ..super::super::tests::plain_view()
        });
        bench.sync();
        assert!(bench.tree.is_enabled(colors) && bench.tree.is_enabled(motion));
        let selected = |bench: &Bench, choice| {
            let choice = bench.tree.get::<SegmentedControl>(choice).unwrap();
            choice.selected().iter().position(|is| *is)
        };
        assert_eq!(selected(&bench, colors), Some(2));
        assert_eq!(selected(&bench, motion), Some(0));

        bench.key(motion, Key::ArrowRight);
        let asked = bench.key(motion, Key::Space);
        let request = Request::SetAppearance {
            colors: None,
            motion: Some(Motion::Full),
        };
        assert_eq!(asked, [Action::Request(request)]);
        // Nothing answered here, so the choice did not hold.
        assert_eq!(selected(&bench, motion), Some(0));
        assert_eq!(selected(&bench, colors), Some(2));
    }

    #[test]
    fn numbers_are_written_with_their_unit() {
        let mut entry = network(1, "/", Some(200), None);
        for (size_in_bytes, expected) in [
            (Some(0), "0 B"),
            (Some(1_023), "1023 B"),
            (Some(1_536), "1.5 KB"),
            (Some(3 * 1_024 * 1_024), "3.0 MB"),
            (None, "—"),
        ] {
            entry.size = size_in_bytes;
            assert_eq!(size(&entry), expected);
        }
        for (ms, expected) in [(Some(0.4), "0 ms"), (Some(1_500.0), "1.5 秒"), (None, "—")] {
            entry.duration_ms = ms;
            assert_eq!(duration(&entry), expected);
        }
    }

    #[test]
    fn an_element_is_asked_for_by_its_selector_and_shown_when_it_arrives() {
        let mut bench = Bench::new();
        bench.show(2);
        let (selector, inspect) = (
            bench.panel.inspector.selector,
            bench.panel.inspector.inspect,
        );
        assert_eq!(bench.key(inspect, Key::Space), []);
        bench.input(selector, Event::Text(" #buy".into()));
        let asked = [Action::Request(Request::Inspect {
            target: Target::Selector("#buy".into()),
        })];
        assert_eq!(bench.key(inspect, Key::Space), asked);
        assert_eq!(bench.key(selector, Key::Enter), asked);

        bench.state.element = Some(ElementInfo {
            selector: "#buy".into(),
            tag: "button".into(),
            text: "買う".into(),
            html: "<button>".into(),
            rect: CssRect {
                x: 80.0,
                y: 420.0,
                width: 240.0,
                height: 56.0,
            },
            styles: vec![("color".into(), "red".into())],
        });
        bench.sync();
        let shown = bench.view_text(bench.panel.inspector.detail);
        for told in [
            "#buy",
            "左 80、上 420",
            "240 × 56",
            "color: red",
            "<button>",
        ] {
            assert!(shown.contains(told), "{told} in {shown}");
        }
    }

    #[test]
    fn the_newest_entry_stays_in_view_until_the_person_scrolls_up() {
        let mut bench = Bench::new();
        let table = bench.panel.console.table;
        bench.state.console = (1..=100)
            .map(|seq| console(seq, Level::Info, "line"))
            .collect();
        bench.sync();
        bench.sync();
        let last_row = |bench: &Bench| {
            let table = bench.tree.get::<TableView>(table).unwrap();
            table.visible_rows().end
        };
        assert_eq!(last_row(&bench), 100);
        bench.key(table, Key::Home);
        assert!(last_row(&bench) < 100);
        bench.state.console.push(console(101, Level::Info, "line"));
        bench.sync();
        assert!(last_row(&bench) < 100);
    }
}
