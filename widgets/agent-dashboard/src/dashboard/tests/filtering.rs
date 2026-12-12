use std::collections::BTreeSet;

use std::time::Duration;

use crate::dashboard::filter::matches;
use noa_gpui_core::StyleSheet;
use noa_gpui_core::clipboard::{Clipboard, MemoryClipboard};
use noa_gpui_core::widgets::{Label, TextField};

use super::*;

fn matching(query: &str) -> BTreeSet<u64> {
    fleet::canned()
        .workers
        .iter()
        .filter(|w| matches(w, query))
        .map(|w| w.pane)
        .collect()
}

#[test]
fn the_filter_matches_label_agent_model_branch_and_task() {
    let set = |panes: &[u64]| panes.iter().copied().collect::<BTreeSet<u64>>();
    assert_eq!(matching("codex"), set(&[13, 15, 19]), "agent");
    assert_eq!(matching("perf"), set(&[13]), "label and branch");
    assert_eq!(matching("テスト"), set(&[11, 14]), "task");
    assert_eq!(matching("claude sonnet"), set(&[14, 18]), "agent and model");
    assert_eq!(matching("claude　sonnet"), set(&[14, 18]), "U+3000");
    assert_eq!(matching("CODEX"), matching("codex"));
    assert_eq!(matching("").len(), 9);
    // Each field on its own: every query is found in that field of its
    // workers and in no other field of any worker.
    assert_eq!(matching("probe"), set(&[13]), "label perf-probe");
    assert_eq!(matching("agy"), set(&[12, 17]), "agent");
    assert_eq!(matching("gpt"), set(&[13, 15, 19]), "model");
    assert_eq!(matching("config-v2"), set(&[15]), "branch feat/config-v2");
    assert_eq!(matching("シナリオ"), set(&[19]), "task e2e シナリオを…");
}

/// `/` as the platform sends it: the key, then the text it types.
fn slash(dashboard: &mut Dashboard, text: &mut TextStore) {
    key(dashboard, text, Key::Char('/'));
    typed(dashboard, text, "/");
}

fn field(dashboard: &Dashboard) -> &TextField {
    dashboard
        .tree
        .get::<TextField>(dashboard.header.filter_field)
        .unwrap()
}

/// The texts the list holds, its toolbar's included.
fn list_texts(dashboard: &Dashboard) -> Vec<String> {
    let list = dashboard.registry.list.as_ref().unwrap().list;
    let panel = dashboard.tree.parent(list).unwrap();
    texts_under(&dashboard.tree, panel)
}

fn count_label(dashboard: &Dashboard) -> Option<String> {
    let id = dashboard.header.match_count;
    let tree = &dashboard.tree;
    (!tree.is_hidden(id)).then(|| tree.get::<Label>(id).unwrap().text().to_owned())
}

#[test]
fn the_filter_applies_to_the_list_and_its_counts() {
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    slash(&mut dashboard, &mut text);
    typed(&mut dashboard, &mut text, "codex");
    // The approval, the failure, then the (quiet) running perf-probe.
    assert_eq!(rows_of(&dashboard), [15, 19, 13]);
    assert_eq!(segment_count(&dashboard, Scope::Current), 3);
    assert_eq!(segment_count(&dashboard, Scope::Attention), 2);
    assert_eq!(segment_count(&dashboard, Scope::Ended), 0);
    assert_eq!(count_label(&dashboard).as_deref(), Some("3 / 9 件"));
    key(&mut dashboard, &mut text, Key::Enter);
    in_scope(&mut dashboard, &mut text, Scope::Ended);
    assert!(rows_of(&dashboard).is_empty());
    assert!(list_texts(&dashboard).contains(&"該当なし".to_owned()));
}

#[test]
fn a_query_of_blanks_shows_the_count() {
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    slash(&mut dashboard, &mut text);
    typed(&mut dashboard, &mut text, "\u{3000}");
    assert_eq!(dashboard.filter.query, "\u{3000}");
    assert_eq!(count_label(&dashboard).as_deref(), Some("9 / 9 件"));
    assert_eq!(rows_of(&dashboard).len(), 7, "現在 hides no one");
    let counts = Scope::ALL.map(|scope| segment_count(&dashboard, scope));
    assert_eq!(counts, [7, 4, 2]);
}

#[test]
fn slash_focuses_the_field_without_typing_a_slash() {
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    slash(&mut dashboard, &mut text);
    assert_eq!(
        dashboard.tree.focused(),
        Some(dashboard.header.filter_field)
    );
    assert_eq!(field(&dashboard).text(), "");
}

/// A click on a row (away from its button) takes the focus out of the
/// field, as a click on space that takes none does: the keys that follow
/// act on that row, and the query stays as typed.
#[test]
fn clicking_a_row_leaves_the_filter_field() {
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    slash(&mut dashboard, &mut text);
    typed(&mut dashboard, &mut text, "codex");
    assert_eq!(rows_of(&dashboard), [15, 19, 13]);
    let pos = row_body(&dashboard, 19);
    let button = PointerButton::Primary;
    dashboard.dispatch(Event::PointerMove { pos }, &mut text);
    dashboard.dispatch(Event::PointerDown { pos, button }, &mut text);
    assert!(!dashboard.pressed_in_filter, "a press in the field, still");
    dashboard.dispatch(Event::PointerUp { pos, button }, &mut text);
    dashboard.prepare(window(), &mut text);
    assert_eq!(dashboard.view.selected, Some(19));
    assert_eq!(dashboard.tree.focused(), None);
    assert_eq!(dashboard.mode(), Mode::Browse);

    stroke(&mut dashboard, &mut text, 'j');
    assert_eq!(dashboard.view.selected, Some(13), "J moves the selection");
    stroke(&mut dashboard, &mut text, 'k');
    assert_eq!(dashboard.view.selected, Some(19), "K moves it back");
    key(&mut dashboard, &mut text, Key::Space);
    assert_eq!(
        dashboard.view.detail,
        Some(19),
        "Space opens the row's drawer"
    );
    assert_eq!(
        dashboard.filter.query, "codex",
        "nothing typed into the field"
    );
    assert_eq!(field(&dashboard).text(), "codex");
}

#[test]
fn digits_type_into_the_filter_without_switching_the_scope() {
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    slash(&mut dashboard, &mut text);
    key(&mut dashboard, &mut text, Key::Char('1'));
    typed(&mut dashboard, &mut text, "1");
    key(&mut dashboard, &mut text, Key::Char('3'));
    typed(&mut dashboard, &mut text, "3");
    assert_eq!(dashboard.view.scope, Scope::Current);
    assert_eq!(dashboard.filter.query, "13");
    assert_eq!(field(&dashboard).text(), "13");
}

#[test]
fn escape_clears_the_filter_and_enter_keeps_it() {
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    slash(&mut dashboard, &mut text);
    typed(&mut dashboard, &mut text, "perf");
    key(&mut dashboard, &mut text, Key::Enter);
    assert_eq!(dashboard.tree.focused(), None);
    assert_eq!(dashboard.filter.query, "perf");
    assert_eq!(count_label(&dashboard).as_deref(), Some("1 / 9 件"));
    // Only the quiet 13 matches; the toolbar says how many need attention
    // outside the filter.
    assert_eq!(rows_of(&dashboard), [13]);
    assert!(list_texts(&dashboard).contains(&crate::dashboard::list::outside_text(4)));

    key(&mut dashboard, &mut text, Key::Escape);
    assert_eq!(dashboard.filter.query, "");
    assert_eq!(field(&dashboard).text(), "");
    assert_eq!(count_label(&dashboard), None);
    assert_eq!(rows_of(&dashboard).len(), 7);
    assert!(!list_texts(&dashboard).contains(&crate::dashboard::list::outside_text(4)));
}

/// Marks the header: a rebuild makes the status label again with the
/// link state, so the mark is gone after one. (Widget ids do not show a
/// rebuild: a new tree hands out the same ids again.)
fn mark_header(dashboard: &mut Dashboard) {
    let status = dashboard.status;
    dashboard
        .tree
        .update::<Label, _>(status, |l, cx| l.set_text(cx, "mark"));
}

fn header_marked(dashboard: &Dashboard) -> bool {
    dashboard
        .tree
        .get::<Label>(dashboard.status)
        .unwrap()
        .text()
        == "mark"
}

#[test]
fn typing_keeps_focus_caret_and_header() {
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    let id = dashboard.header.filter_field;
    slash(&mut dashboard, &mut text);
    mark_header(&mut dashboard);
    typed(&mut dashboard, &mut text, "c");
    typed(&mut dashboard, &mut text, "o");
    assert!(header_marked(&dashboard), "the header was rebuilt");
    assert_eq!(rows_of(&dashboard)[..2], [15, 19], "co");
    assert_eq!(dashboard.header.filter_field, id);
    assert_eq!(dashboard.tree.focused(), Some(id));
    assert_eq!(field(&dashboard).caret(), 2);
}

#[test]
fn a_full_rebuild_keeps_the_query_and_focus() {
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    slash(&mut dashboard, &mut text);
    typed(&mut dashboard, &mut text, "co");
    // The scope switch's last segment rebuilds the whole screen.
    let control = dashboard.registry.scope_control.unwrap();
    let origin = dashboard.tree.window_origin(control).unwrap();
    let size = dashboard.tree.layout(control).unwrap().rect;
    let pos = Point::new(origin.x + size.width - 12.0, origin.y + size.height / 2.0);
    click(&mut dashboard, &mut text, pos);
    assert_eq!(dashboard.view.scope, Scope::Ended);
    let new = dashboard.header.filter_field;
    assert_eq!(field(&dashboard).text(), "co");
    assert_eq!(dashboard.tree.focused(), Some(new));
    assert_eq!(field(&dashboard).caret(), 2);
}

#[test]
fn a_snapshot_waits_for_the_composition() {
    let (channel, snapshots, _notices, _commands) = Channel::detached();
    let mut dashboard = Dashboard::live(Grouping::Orchestrator, channel);
    let mut text = TextStore::new(Default::default());
    dashboard.prepare(window(), &mut text);
    slash(&mut dashboard, &mut text);
    let id = dashboard.header.filter_field;
    let composing = Event::Composition {
        text: "けん".into(),
        cursor: None,
    };
    dashboard.dispatch(composing, &mut text);
    assert!(dashboard.composing());
    snapshots.send(live(fleet::canned(), 0)).unwrap();
    dashboard.before_frame(&mut text);
    dashboard.prepare(window(), &mut text);
    assert_eq!(dashboard.header.filter_field, id);
    assert!(dashboard.composing(), "rebuilt while composing");
    assert!(dashboard.feed.fleet.workers.is_empty());

    typed(&mut dashboard, &mut text, "検");
    dashboard.before_frame(&mut text);
    dashboard.prepare(window(), &mut text);
    assert_eq!(dashboard.feed.fleet.workers.len(), 9, "the snapshot waits");
    assert_eq!(field(&dashboard).text(), "検");
}

#[test]
fn a_held_snapshot_keeps_its_age() {
    let (channel, snapshots, _notices, _commands) = Channel::detached();
    let mut dashboard = Dashboard::live(Grouping::Orchestrator, channel);
    let mut text = TextStore::new(Default::default());
    dashboard.prepare(window(), &mut text);
    slash(&mut dashboard, &mut text);
    let composing = Event::Composition {
        text: "けん".into(),
        cursor: None,
    };
    dashboard.dispatch(composing, &mut text);
    // Synced as it was sent; the composition holds it for 3 s.
    let came = Instant::now();
    snapshots.send(live(fleet::canned(), 0)).unwrap();
    dashboard.take_snapshots(came, &mut text);
    assert!(dashboard.feed.fleet.workers.is_empty(), "held");
    typed(&mut dashboard, &mut text, "検");
    let applied = came + Duration::from_secs(3);
    dashboard.take_snapshots(applied, &mut text);
    assert_eq!(dashboard.feed.fleet.workers.len(), 9, "applied");
    assert_eq!(dashboard.feed.synced_at, Some(came));
    let status = crate::dashboard::health::status(&dashboard.feed, applied);
    assert_eq!(status, "同期済み");
}

#[test]
fn a_full_rebuild_keeps_what_the_app_installed_on_the_tree() {
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    // What the app installs at start: the system clipboard (holding what
    // another app copied), a stylesheet, the OS click interval, and input
    // recording when asked for.
    let mut clipboard = MemoryClipboard::default();
    clipboard.write_text("codex");
    let sheet = StyleSheet::parse("#nothing-here { background-color: red; }").unwrap();
    let tree = dashboard.tree_mut();
    tree.set_clipboard(Box::new(clipboard));
    tree.set_stylesheet(sheet);
    tree.set_multi_click(0.7, 6.0);
    tree.start_recording();

    // A full rebuild: a scope switch.
    key(&mut dashboard, &mut text, Key::Char('3'));
    assert_eq!(dashboard.view.scope, Scope::Ended);

    slash(&mut dashboard, &mut text);
    let command = Modifiers {
        command: true,
        meta: true,
        ..Modifiers::on_apple()
    };
    let paste = Event::KeyDown {
        key: Key::Char('v'),
        modifiers: command,
    };
    dashboard.dispatch(paste, &mut text);
    dashboard.prepare(window(), &mut text);
    assert_eq!(dashboard.filter.query, "codex", "⌘V pastes the copied text");
    assert_eq!(count_label(&dashboard).as_deref(), Some("3 / 9 件"));
    let tree = dashboard.tree();
    let sheet = format!("{:?}", tree.stylesheet());
    assert!(sheet.contains("#nothing-here"), "the stylesheet: {sheet}");
    assert_eq!(tree.multi_click(), (0.7, 6.0));
    assert!(tree.is_recording());
}

/// A live fleet of running workers only (api-refactor, docs-sync,
/// perf-probe): nothing has ended.
fn running_only() -> Snapshot {
    let mut fleet = fleet::canned();
    fleet.workers.retain(|w| w.state == fleet::State::Running);
    live(fleet, 0)
}

/// dashboard-worker-list AC2: an empty scope says so in its own words, or
/// 該当なし under a filter.
#[test]
fn a_query_of_blanks_says_the_empty_scope_has_no_match() {
    let snapshot = running_only();
    let running = snapshot.fleet.workers.len();
    let mut dashboard = Dashboard::of_snapshot(Grouping::Orchestrator, snapshot);
    let mut text = TextStore::new(Default::default());
    dashboard.prepare(window(), &mut text);
    in_scope(&mut dashboard, &mut text, Scope::Ended);
    let texts = list_texts(&dashboard);
    assert!(
        texts.contains(&"終了したワーカーはありません".to_owned()),
        "{texts:?}"
    );
    in_scope(&mut dashboard, &mut text, Scope::Attention);
    assert!(list_texts(&dashboard).contains(&"要対応はありません".to_owned()));

    slash(&mut dashboard, &mut text);
    typed(&mut dashboard, &mut text, "\u{3000}");
    let count = format!("{running} / {running} 件");
    assert_eq!(count_label(&dashboard), Some(count), "the filter is on");
    let texts = list_texts(&dashboard);
    assert!(texts.contains(&"該当なし".to_owned()), "{texts:?}");
    assert_eq!(segment_count(&dashboard, Scope::Current), running);
}

/// W-R8: one word per state. Each `state:` and `need:` value the list shows
/// (承認待ち, 入力待ち, 失敗, 実行中, 出力なし) finds its workers, and the
/// words used before or by Tasks (許可待ち, エラー, 作業中, 静止, 質問,
/// 実行終了) find the same ones, so a saved filter keeps working.
#[test]
fn the_shown_state_words_and_their_old_aliases_find_the_same_workers() {
    for (shown, old) in [
        ("state:承認待ち", "state:許可待ち"),
        ("state:承認待ち", "state:approval"),
        ("state:入力待ち", "state:質問"),
        ("state:失敗", "state:エラー"),
        ("state:失敗", "state:error"),
        ("state:実行中", "state:作業中"),
        ("state:出力なし", "state:静止"),
        ("state:完了", "state:実行終了"),
        ("need:承認待ち", "need:許可待ち"),
        ("need:入力待ち", "need:質問"),
        ("need:失敗", "need:エラー"),
        ("need:出力なし", "need:静止"),
    ] {
        assert!(!matching(shown).is_empty(), "{shown} finds a worker");
        assert_eq!(matching(shown), matching(old), "{shown} = {old}");
    }
    // And each word is the one a row shows for those workers.
    let canned = fleet::canned();
    use crate::fleet::Status;
    for status in [
        Status::Approval,
        Status::Input,
        Status::Failed,
        Status::Running,
    ] {
        let query = format!("state:{}", status.title());
        let found = matching(&query);
        let shown: BTreeSet<u64> = canned
            .workers
            .iter()
            .filter(|w| w.status() == status)
            .map(|w| w.pane)
            .collect();
        assert_eq!(found, shown, "{query}");
    }
}
