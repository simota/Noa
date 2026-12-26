//! AC6: the status bar's badge and status say how far the link can be
//! trusted.
//! Every time here is injected (`apply_received`, `tick`): nothing reads
//! the clock or waits.

use std::time::{Duration, Instant};

use noa_gpui_core::widgets::ScrollView;

use crate::dashboard::health::DEMO_TEXT;
use crate::dashboard::health::{self, Health, STALE_AFTER};

const DEMO: &str = "デモ";
const CONNECTING: &str = "Noa に接続中…";
const LIVE: &str = "Noa 接続中";
const STALE: &str = "遅延";
const DOWN: &str = "Noa 未接続";

fn strong() -> Color {
    Theme::for_appearance(Appearance::Dark).color(Role::Text)
}

use super::*;

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn down(reason: &str) -> Snapshot {
    Snapshot {
        fleet: Fleet::default(),
        link: Link::Down(reason.to_owned()),
        synced_secs: 0,
        can_focus: false,
        can_input: false,
        safe_send: true,
        instance: None,
    }
}

fn status_text(dashboard: &Dashboard) -> String {
    dashboard
        .tree
        .get::<Label>(dashboard.status)
        .unwrap()
        .text()
        .to_owned()
}

fn badge(dashboard: &Dashboard) -> String {
    let tag = dashboard.tree.get::<Tag>(dashboard.foot.badge).unwrap();
    tag.text().to_owned()
}

/// A dashboard on its canned fleet that has just taken a live snapshot with
/// `synced_secs` at `base`, and its frame's tick.
fn live_at(base: Instant, synced_secs: u64) -> (Dashboard, TextStore) {
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    let snapshot = live(fleet::canned(), synced_secs);
    dashboard.apply_received(snapshot, base, &mut text);
    // A frame ticks right after taking a snapshot in.
    dashboard.tick(base);
    (dashboard, text)
}

#[test]
fn health_follows_link_and_age() {
    let down = Link::Down("切断".to_owned());
    let at = |link: Option<&Link>, age: f64, had_data: bool| {
        health::of(link, Duration::from_secs_f64(age), had_data)
    };
    // The canned fleet and a connecting link do not age.
    for age in [0.0, 9.9, 10.0, 60.0] {
        assert_eq!(at(None, age, true), Health::Demo, "demo at {age}");
        assert_eq!(
            at(Some(&Link::Connecting), age, false),
            Health::Connecting,
            "connecting at {age}"
        );
    }
    // A live link is stale from `STALE_AFTER` on, not a moment before.
    assert_eq!(STALE_AFTER, secs(10));
    assert_eq!(at(Some(&Link::Live), 0.0, true), Health::Live);
    assert_eq!(at(Some(&Link::Live), 9.9, true), Health::Live);
    assert_eq!(at(Some(&Link::Live), 10.0, true), Health::Stale);
    // A lost link is down at any age; whether data was shown only changes
    // its text.
    for age in [0.0, 9.9, 10.0] {
        assert_eq!(
            at(Some(&down), age, false),
            Health::Down { had_data: false }
        );
        assert_eq!(at(Some(&down), age, true), Health::Down { had_data: true });
    }
    let badges = [
        (Health::Demo, DEMO),
        (Health::Connecting, CONNECTING),
        (Health::Live, LIVE),
        (Health::Stale, STALE),
        (Health::Down { had_data: false }, DOWN),
        (Health::Down { had_data: true }, DOWN),
    ];
    for (health, word) in badges {
        assert_eq!(
            health.presence(String::new(), false).word,
            word,
            "{health:?}"
        );
    }
}

#[test]
fn the_status_texts_follow_the_table() {
    let base = Instant::now();
    // Demo and connecting: unchanged.
    let (demo, _) = laid_out(Grouping::Orchestrator);
    assert_eq!(status_text(&demo), DEMO_TEXT);
    // Live, just under and at the limit.
    let (mut dashboard, _) = live_at(base, 0);
    dashboard.tick(base + Duration::from_secs_f64(9.9));
    assert_eq!(status_text(&dashboard), "同期済み");
    dashboard.tick(base + secs(10));
    assert_eq!(
        status_text(&dashboard),
        "最後の受信から 10 秒（古いデータ）"
    );
    // Minutes once a minute has passed.
    dashboard.tick(base + secs(125));
    assert_eq!(status_text(&dashboard), "最後の受信から 2 分（古いデータ）");
    // Down with no data ever shown says only why.
    let mut empty = Dashboard::new(Grouping::Orchestrator);
    let mut text = TextStore::new(Default::default());
    empty.prepare(window(), &mut text);
    empty.apply_received(live(Fleet::default(), 0), base, &mut text);
    empty.apply_received(down("接続できません"), base, &mut text);
    empty.tick(base + secs(30));
    assert_eq!(status_text(&empty), "接続できません");
}

#[test]
fn a_live_link_past_the_limit_reads_its_age() {
    let base = Instant::now();
    let (mut dashboard, _) = live_at(base, 0);
    dashboard.tick(base + secs(12));
    assert_eq!(
        status_text(&dashboard),
        "最後の受信から 12 秒（古いデータ）"
    );
}

#[test]
fn a_lost_link_with_data_keeps_the_fleet_and_reads_its_age() {
    let base = Instant::now();
    let (mut dashboard, mut text) = live_at(base, 0);
    dashboard.apply_received(down("接続できません"), base + secs(5), &mut text);
    dashboard.tick(base + secs(5));
    assert_eq!(dashboard.feed.fleet.workers.len(), 9);
    assert_eq!(
        status_text(&dashboard),
        "最後の受信から 5 秒 · 接続できません"
    );
}

#[test]
fn the_status_ticks_without_a_snapshot() {
    let base = Instant::now();
    let (mut dashboard, mut text) = live_at(base, 1);
    assert_eq!(badge(&dashboard), LIVE);

    dashboard.tick(base + secs(3));
    assert_eq!(status_text(&dashboard), "同期済み");
    assert_eq!(badge(&dashboard), LIVE);

    dashboard.tick(base + secs(12));
    let stale = status_text(&dashboard);
    assert!(stale.starts_with("最後の受信から"), "{stale}");
    assert_eq!(stale, "最後の受信から 13 秒（古いデータ）");
    assert_eq!(badge(&dashboard), STALE);

    // A fresh snapshot makes it live again.
    let later = base + secs(20);
    dashboard.apply_received(live(fleet::canned(), 0), later, &mut text);
    dashboard.tick(later);
    assert_eq!(status_text(&dashboard), "同期済み");
    assert_eq!(badge(&dashboard), LIVE);
}

#[test]
fn a_lost_link_keeps_the_last_data_marked_stale() {
    let base = Instant::now();
    let (mut dashboard, mut text) = live_at(base, 0);
    let attention = |dashboard: &Dashboard| {
        let rows = rows_of(dashboard);
        let fleet = &dashboard.feed.fleet;
        let waiting = rows.iter().filter_map(|pane| fleet.worker(*pane));
        Some(waiting.filter(|w| w.needs_attention()).count())
    };
    assert_eq!(attention(&dashboard), Some(4));

    let lost = base + secs(30);
    dashboard.apply_received(down("接続が切れました"), lost, &mut text);
    dashboard.tick(lost);
    dashboard.prepare(window(), &mut text);

    assert_eq!(attention(&dashboard), Some(4), "the last data stays");
    assert_eq!(dashboard.feed.fleet.workers.len(), 9);
    let status = status_text(&dashboard);
    assert_eq!(badge(&dashboard), DOWN);
    assert!(status.contains("最後の受信から"), "{status}");
    assert_eq!(status, "最後の受信から 30 秒 · 接続が切れました");
    assert_eq!(badge(&dashboard), DOWN);

    // The age keeps counting while the link stays down.
    dashboard.tick(base + secs(200));
    assert_eq!(
        status_text(&dashboard),
        "最後の受信から 3 分 · 接続が切れました"
    );

    // The server comes back: live data replaces it.
    let back = base + secs(210);
    dashboard.apply_received(live(fleet::canned(), 0), back, &mut text);
    dashboard.tick(back);
    assert_eq!(status_text(&dashboard), "同期済み");
    assert_eq!(badge(&dashboard), LIVE);
}

#[test]
fn a_lost_link_with_nothing_shown_says_only_why() {
    let base = Instant::now();
    let mut dashboard = Dashboard::new(Grouping::Orchestrator);
    let mut text = TextStore::new(Default::default());
    dashboard.prepare(window(), &mut text);
    dashboard.apply_received(live(Fleet::default(), 0), base, &mut text);
    dashboard.apply_received(down("接続できません"), base + secs(1), &mut text);
    dashboard.tick(base + secs(40));
    assert!(dashboard.feed.fleet.workers.is_empty());
    assert_eq!(status_text(&dashboard), "接続できません");
    assert_eq!(badge(&dashboard), DOWN);
}

#[test]
fn only_a_down_link_keeps_the_old_workers() {
    let old = fleet::canned();
    let kept = |new: Fleet, link: Link| health::keep_on_down(&old, new, &link);
    let down = Link::Down("x".to_owned());
    assert_eq!(kept(Fleet::default(), down.clone()), old);
    // A Down snapshot that brings workers shows them.
    let one = Fleet {
        workers: vec![old.workers[0].clone()],
        ..Fleet::default()
    };
    assert_eq!(kept(one.clone(), down.clone()), one);
    // Other links show what they bring, an empty fleet included.
    assert_eq!(kept(Fleet::default(), Link::Live), Fleet::default());
    assert_eq!(kept(Fleet::default(), Link::Connecting), Fleet::default());
    // With nothing before, there is nothing to keep.
    assert_eq!(
        health::keep_on_down(&Fleet::default(), Fleet::default(), &down),
        Fleet::default()
    );
}

#[test]
fn a_notice_leaves_the_link_state_readable() {
    let base = Instant::now();
    let (mut dashboard, mut text) = live_at(base, 0);
    let lost = base + secs(30);
    dashboard.apply_received(down("接続が切れました"), lost, &mut text);
    dashboard.show_notice_at("通知です".to_owned(), lost);
    assert_eq!(notice_of(&dashboard), "通知です");
    assert_eq!(
        status_text(&dashboard),
        "最後の受信から 30 秒 · 接続が切れました"
    );
    assert_eq!(badge(&dashboard), DOWN);
    // After `NOTICE_FOR` the notice line is empty again.
    dashboard.tick(lost + NOTICE_FOR);
    assert_eq!(notice_of(&dashboard), "");
    assert_eq!(badge(&dashboard), DOWN);
}

#[test]
fn a_rebuilt_header_starts_on_the_text_tick_will_set() {
    let base = Instant::now();
    for (synced, whole) in [
        (2, "同期済み"),
        (14, "最後の受信から 14 秒（古いデータ）"),
        (130, "最後の受信から 2 分（古いデータ）"),
    ] {
        let (dashboard, _) = live_at(base, synced);
        let feed = &dashboard.feed;
        // What the builder writes reads no clock: it is what `status` says
        // when the snapshot came, which is when the frame's `tick` is.
        let initial = health::initial_status(feed);
        assert_eq!(initial, health::status(feed, base), "{synced}");
        assert_eq!(initial, whole, "{synced}");
    }
    // The header a rebuild made, before any tick, carries that text.
    let (mut dashboard, mut text) = live_at(base, 2);
    dashboard.rebuilt(dashboard.view, &mut text);
    assert_eq!(status_text(&dashboard), "同期済み");
    // Down: the last data and the age as of the snapshot.
    let lost = base + secs(30);
    dashboard.apply_received(down("切れた"), lost, &mut text);
    dashboard.show_notice_at("通知".to_owned(), lost);
    dashboard.rebuilt(dashboard.view, &mut text);
    assert_eq!(notice_of(&dashboard), "通知", "a fresh notice stays");
    assert_eq!(badge(&dashboard), DOWN);
}

/// The colour the status label's text is drawn in.
fn text_color(dashboard: &mut Dashboard, text: &mut TextStore) -> Color {
    dashboard.prepare(window(), text);
    let [x, y, _, h] = rect(&dashboard.tree, dashboard.status);
    dashboard
        .display_list()
        .commands()
        .iter()
        .rev()
        .find_map(|command| match command {
            DrawCommand::Text { rect, color, .. }
                if (rect.x - x).abs() <= 0.5 && rect.y >= y - 0.5 && rect.y <= y + h =>
            {
                Some(*color)
            }
            _ => None,
        })
        .expect("the status is drawn")
}

/// The status as drawn: its text, its colour and the badge's word.
fn drawn(dashboard: &mut Dashboard, text: &mut TextStore) -> (String, Color, String) {
    let color = text_color(dashboard, text);
    (status_text(dashboard), color, badge(dashboard))
}

#[test]
fn a_rebuilt_header_draws_the_health_it_had() {
    let base = Instant::now();
    // A snapshot that came already stale; the frame ticks at its arrival.
    let (mut stale, mut text) = live_at(base, 14);
    let before = drawn(&mut stale, &mut text);
    assert_eq!(
        before,
        (
            "最後の受信から 14 秒（古いデータ）".to_owned(),
            strong(),
            STALE.to_owned()
        )
    );
    // A rebuild between frames (a click, an accessibility action) draws
    // what the last tick did, with no tick of its own.
    stale.rebuilt(stale.view, &mut text);
    assert_eq!(drawn(&mut stale, &mut text), before, "stale");

    let (mut lost, mut text) = live_at(base, 0);
    let at = base + secs(30);
    lost.apply_received(down("接続が切れました"), at, &mut text);
    lost.tick(at);
    let (_, color, badge) = drawn(&mut lost, &mut text);
    assert_eq!((color, badge), (strong(), DOWN.to_owned()));
    lost.rebuilt(lost.view, &mut text);
    let (status, color, badge) = drawn(&mut lost, &mut text);
    assert_eq!(
        (color, badge),
        (strong(), DOWN.to_owned()),
        "a lost link with its data reads down after the rebuild"
    );
    assert!(status.starts_with("最後の受信から"), "{status}");
}

#[test]
fn a_fleet_that_emptied_still_had_data() {
    let base = Instant::now();
    let (mut dashboard, mut text) = live_at(base, 0);
    // Every worker closes, then the link is lost.
    let emptied = base + secs(5);
    dashboard.apply_received(live(Fleet::default(), 0), emptied, &mut text);
    dashboard.tick(emptied);
    let lost = base + secs(35);
    dashboard.apply_received(down("終了"), lost, &mut text);
    dashboard.tick(lost);
    assert!(
        dashboard.feed.fleet.workers.is_empty(),
        "the list stays empty"
    );
    assert_eq!(status_text(&dashboard), "最後の受信から 30 秒 · 終了");
    // A rebuild does not forget it.
    dashboard.rebuilt(dashboard.view, &mut text);
    assert_eq!(status_text(&dashboard), "最後の受信から 30 秒 · 終了");
    assert_eq!(badge(&dashboard), DOWN);
}

#[test]
fn a_rebuild_between_frames_keeps_the_age() {
    let base = Instant::now();
    // Live, 30 s after the last answer: stale, as the last frame drew it.
    let (mut dashboard, mut text) = live_at(base, 0);
    dashboard.tick(base + secs(30));
    let before = drawn(&mut dashboard, &mut text);
    assert_eq!(
        before,
        (
            "最後の受信から 30 秒（古いデータ）".to_owned(),
            strong(),
            STALE.to_owned()
        )
    );
    dashboard.rebuilt(dashboard.view, &mut text);
    assert_eq!(drawn(&mut dashboard, &mut text), before, "stale");

    // Down with its data, a minute after the link was lost.
    let lost = base + secs(40);
    dashboard.apply_received(down("接続が切れました"), lost, &mut text);
    dashboard.tick(lost + secs(60));
    let before = drawn(&mut dashboard, &mut text);
    assert_eq!(before.0, "最後の受信から 2 分 · 接続が切れました");
    dashboard.rebuilt(dashboard.view, &mut text);
    assert_eq!(drawn(&mut dashboard, &mut text), before, "down");
}

#[test]
fn a_reason_with_line_breaks_shows_on_one_line() {
    let base = Instant::now();
    let (mut dashboard, mut text) = live_at(base, 0);
    let lost = base + secs(30);
    dashboard.apply_received(down("A\nB\r\nC\tD\u{2028}E\nF"), lost, &mut text);
    dashboard.tick(lost);
    assert_eq!(
        status_text(&dashboard),
        "最後の受信から 30 秒 · A B  C D E F"
    );
    dashboard.prepare(window(), &mut text);
    let [_, y, _, h] = rect(&dashboard.tree, dashboard.status);
    let [_, bar_y, _, bar_h] = rect(&dashboard.tree, foot_bar(&dashboard));
    assert!(h < 24.0, "{h} px tall");
    assert!(
        y >= bar_y && y + h <= bar_y + bar_h,
        "{y} + {h} leaves the bar"
    );

    // With no data ever shown, the reason alone is on one line too.
    let mut empty = Dashboard::new(Grouping::Orchestrator);
    empty.prepare(window(), &mut text);
    empty.apply_received(live(Fleet::default(), 0), base, &mut text);
    empty.apply_received(down("接続\nできません"), base, &mut text);
    empty.tick(base);
    assert_eq!(status_text(&empty), "接続 できません");
}

#[test]
fn a_notice_with_line_breaks_shows_on_one_line() {
    let base = Instant::now();
    let (mut dashboard, _text) = live_at(base, 0);
    dashboard.show_notice_at("移動できません:\nno such pane".to_owned(), base);
    assert_eq!(notice_of(&dashboard), "移動できません: no such pane");
}

/// A live screen fed by the test, laid out, that has taken in the canned
/// fleet at `base`, with the filter field composing "けん".
fn composing_live_at(base: Instant) -> (Dashboard, TextStore, std::sync::mpsc::Sender<Snapshot>) {
    let (channel, snapshots, _notices, _commands) = Channel::detached();
    let mut dashboard = Dashboard::live(Grouping::Orchestrator, channel);
    let mut text = TextStore::new(Default::default());
    dashboard.prepare(window(), &mut text);
    snapshots.send(live(fleet::canned(), 0)).unwrap();
    dashboard.frame(base, &mut text);
    typed(&mut dashboard, &mut text, "/");
    let composing = Event::Composition {
        text: "けん".into(),
        cursor: None,
    };
    dashboard.dispatch(composing, &mut text);
    dashboard.prepare(window(), &mut text);
    assert!(dashboard.composing());
    (dashboard, text, snapshots)
}

#[test]
fn a_lost_link_shows_while_a_composition_holds_the_snapshot() {
    let base = Instant::now();
    let (mut dashboard, mut text, snapshots) = composing_live_at(base);
    let field = dashboard.header.filter_field;
    let lost = base + secs(30);
    snapshots.send(down("接続が切れました")).unwrap();
    dashboard.frame(lost, &mut text);
    dashboard.prepare(window(), &mut text);

    // The body and the field wait for the composition ...
    assert!(dashboard.pending.is_some(), "held");
    assert_eq!(dashboard.feed.link, Some(Link::Live));
    assert_eq!(dashboard.header.filter_field, field);
    assert!(dashboard.composing(), "the composition goes on");
    let down_text = "最後の受信から 30 秒 · 接続が切れました";
    assert_eq!(
        drawn(&mut dashboard, &mut text),
        (down_text.into(), strong(), DOWN.to_owned()),
        "the status bar reads down while the body holds the live snapshot"
    );
    dashboard.tick(base + secs(40));
    let (status, color, badge) = drawn(&mut dashboard, &mut text);
    assert_eq!(status, "最後の受信から 40 秒 · 接続が切れました");
    assert_eq!(
        (color, badge),
        (strong(), DOWN.to_owned()),
        "it stays down as time passes, never 遅延"
    );

    // The composition ends: the snapshot is taken in, the header unchanged.
    typed(&mut dashboard, &mut text, "検");
    dashboard.frame(base + secs(41), &mut text);
    assert!(dashboard.pending.is_none());
    assert!(matches!(dashboard.feed.link, Some(Link::Down(_))));
    assert_eq!(dashboard.feed.fleet.workers.len(), 9, "the last data stays");
    let (status, color, dot) = drawn(&mut dashboard, &mut text);
    assert_eq!(status, "最後の受信から 41 秒 · 接続が切れました");
    assert_eq!((color, dot), (strong(), DOWN.to_owned()));
}

#[test]
fn a_held_snapshot_from_a_link_back_up_shows_it_live() {
    let base = Instant::now();
    let (mut dashboard, mut text, snapshots) = composing_live_at(base);
    snapshots.send(down("切れた")).unwrap();
    // A composition already under way holds what comes next as well.
    typed(&mut dashboard, &mut text, "検");
    dashboard.frame(base + secs(5), &mut text);
    let composing = Event::Composition {
        text: "けん".into(),
        cursor: None,
    };
    dashboard.dispatch(composing, &mut text);
    let back = base + secs(60);
    let mut fewer = fleet::canned();
    fewer.workers.truncate(4);
    snapshots.send(live(fewer, 1)).unwrap();
    dashboard.frame(back, &mut text);
    assert!(dashboard.pending.is_some(), "held");
    assert_eq!(dashboard.feed.fleet.workers.len(), 9, "the body waits");
    // The header says the link state the held snapshot brings, as of when
    // it came.
    let live_text = "同期済み".to_owned();
    let muted = dashboard.tree.theme().color(Role::Muted);
    assert_eq!(
        drawn(&mut dashboard, &mut text),
        (live_text, muted, LIVE.to_owned())
    );
}

#[test]
fn a_notice_asks_for_the_frame_that_ends_it() {
    // The demo: no feed wakes the window, only what the screen asks for.
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    assert_eq!(dashboard.tree.next_timer(), None);
    key(&mut dashboard, &mut text, Key::Enter);
    assert_eq!(notice_of(&dashboard), NOTHING_SELECTED);
    let (_, at) = dashboard.feed.notice.clone().expect("a notice");
    // The tests' tree clock stands at 0: the frame is asked for at the
    // moment the notice ends.
    assert_eq!(dashboard.tree.now(), 0.0);
    assert_eq!(dashboard.tree.next_timer(), Some(NOTICE_FOR.as_secs_f64()));

    // A rebuild (a panel toggled) asks again, on its new header.
    key(&mut dashboard, &mut text, Key::Char('5'));
    assert_eq!(dashboard.tree.next_timer(), Some(NOTICE_FOR.as_secs_f64()));
    key(&mut dashboard, &mut text, Key::Char('5'));

    // A frame that comes a little early asks for what is left.
    let early = at + NOTICE_FOR - Duration::from_millis(250);
    dashboard.frame(early, &mut text);
    assert_eq!(notice_of(&dashboard), NOTHING_SELECTED);
    assert_eq!(dashboard.tree.next_timer(), Some(0.25));

    // The frame the timer brings ends the notice.
    dashboard.frame(at + NOTICE_FOR, &mut text);
    assert_eq!(notice_of(&dashboard), "");
    assert_eq!(status_text(&dashboard), DEMO_TEXT);
}

#[test]
fn the_empty_body_gives_the_reason_on_one_line() {
    let down = down("A\nB\u{2029}\u{5D0}\tC");
    let mut dashboard = Dashboard::of_snapshot(Grouping::Orchestrator, down);
    let mut text = TextStore::new(Default::default());
    dashboard.prepare(window(), &mut text);
    assert!(dashboard.registry.list.is_none(), "no list without workers");
    let tree = &dashboard.tree;
    let texts = labels_under(tree, tree.root().unwrap());
    let reason = "Noa に接続できません: A B \u{5D0} C";
    assert!(texts.iter().any(|t| t == reason), "{texts:?}");
    assert!(
        texts.iter().all(|t| !t.contains(['\n', '\t', '\u{2029}'])),
        "{texts:?}"
    );
    assert_eq!(status_text(&dashboard), "A B \u{5D0} C");
}

#[test]
fn a_header_built_before_any_tick_draws_the_feeds_health() {
    let base = Instant::now();
    let built = |feed: Feed| {
        let mut dashboard = Dashboard::start(View::of(Grouping::Orchestrator), feed);
        let mut text = TextStore::new(Default::default());
        assert_eq!(dashboard.ticked, None, "no frame has ticked");
        drawn(&mut dashboard, &mut text)
    };
    let accepted = |snapshots: Vec<(Snapshot, Instant)>| {
        let mut feed = Feed::default();
        for (snapshot, at) in snapshots {
            let fleet = health::keep_on_down(&feed.fleet, snapshot.fleet.clone(), &snapshot.link);
            feed.accept(fleet, snapshot, at);
        }
        feed
    };
    let muted = Dashboard::new(Grouping::Orchestrator)
        .tree
        .theme()
        .color(Role::Muted);

    let fresh = accepted(vec![(live(fleet::canned(), 2), base)]);
    assert_eq!(built(fresh), ("同期済み".into(), muted, LIVE.to_owned()));
    let stale = accepted(vec![(live(fleet::canned(), 14), base)]);
    assert_eq!(
        built(stale),
        (
            "最後の受信から 14 秒（古いデータ）".into(),
            strong(),
            STALE.to_owned()
        )
    );
    let lost = accepted(vec![
        (live(fleet::canned(), 0), base),
        (down("切れた"), base + secs(30)),
    ]);
    let (status, color, dot) = built(lost);
    assert!(status.starts_with("最後の受信から"), "{status}");
    assert!(status.ends_with("· 切れた"), "{status}");
    assert_eq!((color, dot), (strong(), DOWN.to_owned()));
    let never = accepted(vec![(down("接続できません"), base)]);
    assert_eq!(
        built(never),
        ("接続できません".into(), strong(), DOWN.to_owned())
    );
    let connecting = Feed {
        link: Some(Link::Connecting),
        ..Feed::default()
    };
    assert_eq!(
        built(connecting),
        ("Noa に接続しています…".into(), muted, CONNECTING.to_owned())
    );
    let demo = Feed::demo();
    assert_eq!(built(demo), (DEMO_TEXT.into(), muted, DEMO.to_owned()));
}

#[test]
fn a_link_that_grants_only_read_says_so_in_the_status_bar() {
    let base = Instant::now();
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    let read = Snapshot {
        can_focus: false,
        can_input: false,
        ..live(fleet::canned(), 0)
    };
    dashboard.apply_received(read, base, &mut text);
    dashboard.tick(base);
    assert_eq!(badge(&dashboard), "閲覧専用");
    assert_eq!(
        status_text(&dashboard),
        format!("同期済み · {}", health::READ_ONLY)
    );
    let control = Snapshot {
        can_focus: true,
        can_input: false,
        ..live(fleet::canned(), 0)
    };
    dashboard.apply_received(control, base, &mut text);
    dashboard.tick(base);
    assert_eq!(badge(&dashboard), LIVE);
}

fn alert_text(dashboard: &Dashboard) -> Option<String> {
    let tree = &dashboard.tree;
    (!tree.is_hidden(dashboard.alert.band)).then(|| {
        let label = tree.get::<Label>(dashboard.alert.body).unwrap();
        label.text().to_owned()
    })
}

#[test]
fn a_lost_link_that_keeps_the_last_workers_says_why_whole_under_the_header() {
    let base = Instant::now();
    let (mut dashboard, mut text) = live_at(base, 0);
    assert_eq!(alert_text(&dashboard), None);
    let reason = "接続が切れました。".repeat(20);
    dashboard.apply_received(down(&reason), base + secs(30), &mut text);
    dashboard.tick(base + secs(30));
    dashboard.prepare(window(), &mut text);
    assert_eq!(alert_text(&dashboard), Some(health::lost_text(&reason)));
    let band = rect(&dashboard.tree, dashboard.alert.band);
    assert!(band[3] > 0.0, "the band takes room: {band:?}");
    let body = dashboard.tree.get::<Label>(dashboard.alert.body).unwrap();
    assert_eq!(body.shown_text(), body.text(), "the reason is not cut");

    let back = base + secs(40);
    dashboard.apply_received(live(fleet::canned(), 0), back, &mut text);
    dashboard.tick(back);
    dashboard.prepare(window(), &mut text);
    assert_eq!(alert_text(&dashboard), None);
    assert_eq!(rect(&dashboard.tree, dashboard.alert.band)[3], 0.0);

    let mut empty = Dashboard::new(Grouping::Orchestrator);
    empty.prepare(window(), &mut text);
    empty.apply_received(live(Fleet::default(), 0), base, &mut text);
    empty.apply_received(down("接続できません"), base, &mut text);
    empty.tick(base);
    assert_eq!(alert_text(&empty), None);
}

#[test]
fn a_very_long_reason_keeps_the_list_on_screen_and_scrolls_inside_the_band() {
    let base = Instant::now();
    let (mut dashboard, mut text) = live_at(base, 0);
    let reason = "接続に失敗しました。".repeat(240);
    dashboard.apply_received(down(&reason), base + secs(30), &mut text);
    dashboard.tick(base + secs(30));
    let size = Size::new(900.0, 640.0);
    dashboard.prepare(size, &mut text);

    let body = rect(&dashboard.tree, dashboard.body);
    assert!(
        body[1] + body[3] / 2.0 < size.height,
        "the list starts inside the window: {body:?}"
    );
    let band = rect(&dashboard.tree, dashboard.alert.band);
    assert!(
        band[3] < size.height / 3.0,
        "the band stays short: {band:?}"
    );
    let label = dashboard.tree.get::<Label>(dashboard.alert.body).unwrap();
    assert_eq!(
        label.shown_text(),
        health::lost_text(&reason),
        "nothing is cut"
    );
    let whole = rect(&dashboard.tree, dashboard.alert.body);
    assert!(
        whole[3] > band[3],
        "the rest is read by scrolling: {whole:?}"
    );

    let mut changed = 0;
    while dashboard.prepare(size, &mut text) {
        changed += 1;
        assert!(changed < 5, "never settles");
    }
    assert!(!dashboard.tree.wants_animation_frame());

    let viewport = dashboard.tree.parent(dashboard.alert.body).unwrap();
    let first = dashboard.view.first;
    let pos = center(&dashboard.tree, viewport);
    let delta = Point::new(0.0, -40.0);
    dashboard.dispatch(
        Event::Wheel {
            pos,
            delta,
            glide: false,
        },
        &mut text,
    );
    dashboard.prepare(size, &mut text);
    let scrolled = dashboard.tree.get::<ScrollView>(viewport).unwrap();
    assert!(scrolled.offset() > 0.0, "the wheel scrolls the band");
    assert_eq!(
        dashboard.view.first, first,
        "and leaves the list where it was"
    );
}
