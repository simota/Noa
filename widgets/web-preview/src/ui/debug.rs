use std::borrow::Cow;
use std::rc::Rc;

use noa_gpui_core::style::{AlignItems, JustifyContent};
use noa_gpui_core::widgets::{
    ButtonClicked, CheckState, Checkbox, CheckboxChanged, ColumnAlign, Container, ControlSize,
    Label, PopUpButton, RowSelectionChanged, SearchField, SearchSubmitted, SegmentMode,
    SegmentedControl, SelectionChanged, SelectionMode, TableColumn, TableData, TableView,
    TextChanged, TextField, TextSubmitted, TextView, Tone, Truncation,
};
use noa_gpui_core::{Message, UiTree, WidgetId};
use noa_gpui_text::TextStore;
use web_preview::model::{
    ConsoleEntry, ConsoleFilter, ConsoleSource, ElementInfo, Header, Level, NetworkEntry,
    NetworkFilter, Target,
};
use web_preview::wire::Request;

use super::panel::{Action, Panel, UiState};
use crate::appearance::{font, space};
use crate::chrome::controls::control_size;
use crate::chrome::emphasis::{Emphasis, button};
use crate::chrome::look::Look;
use crate::chrome::text::Text;

const VIEWS: [&str; 3] = ["コンソール", "ネットワーク", "要素"];
const LEVELS: [(&str, Option<Level>); 4] = [
    ("すべて", None),
    ("情報以上", Some(Level::Info)),
    ("警告以上", Some(Level::Warning)),
    ("エラーのみ", Some(Level::Error)),
];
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
    detail: WidgetId,
    all: Vec<E>,
    shown: Rc<[E]>,
    filter: E::Filter,
    filter_changed: bool,
    selected: Option<u64>,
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
        let detail = tree.insert(
            Some(page),
            TextView::new(font(E::DETAIL_HEIGHT)).read_only(true),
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
            detail,
            all: Vec::new(),
            shown,
            filter: E::Filter::default(),
            filter_changed: false,
            selected: None,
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

    fn show_detail(&mut self, tree: &mut UiTree) {
        let selected = self.selected.and_then(|seq| self.row_of(seq));
        let detail = selected.map(|row| self.shown[row].detail());
        tree.set_hidden(self.detail, detail.is_none());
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
    Container::column().gap(space(8.0)).grow(1.0)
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
    const KIB: f64 = 1_024.0;
    match entry.size.map(|size| (size, size as f64 / KIB)) {
        None => "—".into(),
        Some((size, kib)) if kib < 1.0 => format!("{size} B"),
        Some((_, kib)) if kib < KIB => format!("{kib:.1} KB"),
        Some((_, kib)) => format!("{:.1} MB", kib / KIB),
    }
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
    inspector: Inspector,
}

impl DebugPanel {
    fn show_view(&self, tree: &mut UiTree, view: usize) {
        let pages = [self.console.page, self.network.page, self.inspector.page];
        for (index, page) in pages.into_iter().enumerate() {
            tree.set_hidden(page, index != view);
        }
    }
}

impl Panel for DebugPanel {
    fn build(tree: &mut UiTree, parent: WidgetId, _state: &UiState) -> Self {
        let root = tree.insert(
            Some(parent),
            Container::column()
                .padding(space(12.0))
                .gap(space(10.0))
                .grow(1.0)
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

        let panel = Self {
            troubles,
            views,
            console,
            level,
            network,
            failed_only,
            inspector: Inspector::build(tree, root),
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
        self.inspector.sync(tree, state.element.as_ref());
    }

    fn handle(&mut self, message: &Message, tree: &mut UiTree, _state: &UiState) -> Vec<Action> {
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
    use noa_gpui_core::{Event, Key, Style};
    use noa_gpui_scene::Size;
    use web_preview::model::{CssRect, Feedback};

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
            let window = tree.insert(None, Container::new(style));
            let state = UiState {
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
