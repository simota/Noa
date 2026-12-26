use noa_gpui_core::widgets::{
    ComboBox, Label, PopUpButton, Pressable, SegmentedControl, Switch, TextArea,
};
use noa_gpui_core::{Event, PointerButton};
use noa_gpui_scene::Point;

use discussion::model::types::{
    AgentChoice, AgentSetup, Debate, DebateStatus, MAX_PANEL, MinuteSection, RoundKind,
};

use super::*;
use crate::live::{TestFeed, test_channel};

include!("expansion_tests.rs");

fn window() -> Size {
    Size::new(1440.0, 900.0)
}

fn laid_out() -> (Discussion, TextStore) {
    let mut screen = Discussion::demo();
    let mut text = TextStore::new(Default::default());
    screen.prepare(window(), &mut text);
    (screen, text)
}

fn p(id: &str) -> PartId {
    PartId::new(id)
}

fn i(id: &str) -> IssueId {
    IssueId::new(id)
}

fn widget_for(screen: &Discussion, action: &Action) -> WidgetId {
    screen
        .actions
        .iter()
        .find(|(_, a)| a == action)
        .map(|(id, _)| *id)
        .unwrap_or_else(|| panic!("no widget for {action:?}"))
}

fn has_widget_for(screen: &Discussion, action: &Action) -> bool {
    screen.actions.iter().any(|(_, a)| a == action)
}

fn click(screen: &mut Discussion, text: &mut TextStore, id: WidgetId) {
    let origin = screen.tree.window_origin(id).unwrap();
    let rect = screen.tree.layout(id).unwrap().rect;
    let pos = Point::new(origin.x + rect.width / 2.0, origin.y + rect.height / 2.0);
    let button = PointerButton::Primary;
    screen.dispatch(Event::PointerMove { pos }, text);
    screen.dispatch(Event::PointerDown { pos, button }, text);
    screen.dispatch(Event::PointerUp { pos, button }, text);
    screen.prepare(window(), text);
}

fn selected_view(screen: &Discussion) -> usize {
    let tabs = screen
        .center_tabs
        .expect("the chat and map show their views");
    screen
        .tree
        .get::<SegmentedControl>(tabs)
        .unwrap()
        .selected()
        .iter()
        .position(|on| *on)
        .unwrap()
}

fn choose_view(screen: &mut Discussion, text: &mut TextStore, target: usize) {
    let current = selected_view(screen);
    screen.tree.set_focus(screen.center_tabs);
    for _ in 0..current.abs_diff(target) {
        press(
            screen,
            text,
            if target > current {
                noa_gpui_core::Key::ArrowRight
            } else {
                noa_gpui_core::Key::ArrowLeft
            },
        );
    }
    press(screen, text, noa_gpui_core::Key::Space);
}

fn open_tools(screen: &mut Discussion, text: &mut TextStore) {
    if !screen.tools_open {
        let toggle = widget_for(screen, &Action::ToggleTools);
        click(screen, text, toggle);
    }
}

fn press(screen: &mut Discussion, text: &mut TextStore, key: noa_gpui_core::Key) {
    screen.dispatch(
        Event::KeyDown {
            key,
            modifiers: Default::default(),
        },
        text,
    );
    screen.prepare(window(), text);
}

/// Runs every animation to its end, as the frames of the next second do: a
/// dialog that was answered is gone after it.
fn settle(screen: &mut Discussion, text: &mut TextStore) {
    let later = screen.tree.now() + 5.0;
    screen.tree.set_now(later);
    screen.animate(later, text);
    screen.prepare(window(), text);
}

fn rect(tree: &UiTree, id: WidgetId) -> [f32; 4] {
    let origin = tree.window_origin(id).unwrap();
    let size = tree.layout(id).unwrap().rect;
    [origin.x, origin.y, size.width, size.height]
}

// ── Layout ──────────────────────────────────────────────────────────────────

#[test]
fn the_three_panes_sit_side_by_side() {
    let (screen, _text) = laid_out();
    let tree = &screen.tree;
    let [tx, ty, tw, th] = rect(tree, screen.tree_host);
    let [cx, _, cw, _] = rect(tree, screen.center_host);
    let [mx, _, mw, _] = rect(tree, screen.minutes_host);
    let band = screen.header.bar;
    let [bx, by, _, bh] = rect(tree, band);
    assert_eq!((bx, by), (0.0, 0.0));
    assert_eq!((tx, ty), (0.0, by + bh));
    assert!((tw - TREE_WIDTH).abs() < 1.0, "tree {tw}");
    assert!((mw - MINUTES_WIDTH).abs() < 1.0, "minutes {mw}");
    assert!(tx + tw <= cx && cx + cw <= mx, "{tx} {tw} {cx} {cw} {mx}");
    assert!(mx + mw <= window().width + 0.5);
    assert!(th > 800.0, "the panes fill the height: {th}");
    assert!(screen.tree.is_hidden(screen.start.root));
}

#[test]
fn at_the_smallest_window_every_pane_fits_inside_it() {
    let (w, h) = MIN_WINDOW;
    let mut screen = Discussion::demo();
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(w as f32, h as f32), &mut text);
    let [mx, _, mw, _] = rect(&screen.tree, screen.minutes_host);
    assert!(
        mx + mw <= w as f32 + 0.5,
        "minutes pane ends at {}",
        mx + mw
    );
    let [_, y, _, sh] = rect(&screen.tree, screen.composer.send);
    assert!(y + sh <= h as f32, "send button at {y}+{sh}");
}

#[test]
fn the_composer_stays_below_the_chat_in_view() {
    let (screen, _text) = laid_out();
    let [_, y, _, h] = rect(&screen.tree, screen.composer.send);
    assert!(y + h <= window().height, "send button at {y}+{h}");
    let [_, cy, _, ch] = rect(&screen.tree, screen.center_host);
    assert!(
        cy + ch <= y,
        "chat ends at {} below the composer at {y}",
        cy + ch
    );
}

#[test]
fn every_issue_row_and_minutes_link_is_clickable() {
    let (screen, _text) = laid_out();
    for issue in ["A", "B", "B1", "C", "D"] {
        assert!(
            has_widget_for(&screen, &Action::Filter(i(issue))),
            "{issue}"
        );
    }
    let session = screen.session.as_ref().unwrap();
    let linked = MinuteSection::ALL
        .iter()
        .flat_map(|s| session.minutes.section(*s))
        .flat_map(|item| &item.issues)
        .count();
    assert!(linked > 0);
}

// ── Issue filter ────────────────────────────────────────────────────────────

#[test]
fn clicking_an_issue_filters_the_chat_to_its_subtree() {
    let (mut screen, mut text) = laid_out();
    let session = screen.session.clone().unwrap();
    let all = chat::visible(&session, None).len();
    let row = widget_for(&screen, &Action::Filter(i("B")));
    click(&mut screen, &mut text, row);
    assert_eq!(screen.filter, Some(i("B")));

    let shown = chat::visible(&session, screen.filter.as_ref());
    assert!(!shown.is_empty() && shown.len() < all);
    let family = subtree(&session, &i("B"));
    assert_eq!(family, BTreeSet::from([i("B"), i("B1")]));
    for message in &shown {
        assert!(is_about(&session, message, &family), "{}", message.id);
    }
    // A sub-issue's messages and the debate on B come along.
    assert!(shown.iter().any(|m| m.issues.contains(&i("B1"))));
    assert!(shown.iter().any(|m| m.kind == MsgKind::Verdict));
    // Untagged messages stay out.
    assert!(shown.iter().all(|m| m.kind != MsgKind::Intervention));
}

#[test]
fn clicking_the_same_issue_again_or_clear_shows_everything() {
    let (mut screen, mut text) = laid_out();
    screen.run(Action::Filter(i("C")), &mut text);
    assert_eq!(screen.filter, Some(i("C")));
    screen.run(Action::Filter(i("C")), &mut text);
    assert_eq!(screen.filter, None);

    screen.run(Action::Filter(i("A")), &mut text);
    screen.prepare(window(), &mut text);
    let clear = widget_for(&screen, &Action::ClearFilter);
    click(&mut screen, &mut text, clear);
    assert_eq!(screen.filter, None);
}

#[test]
fn an_issues_individual_stances_are_available_when_it_is_selected() {
    let (mut screen, mut text) = laid_out();
    let session = screen.session.as_ref().unwrap();
    let issue = session.issues.get(&i("B")).unwrap();
    let stances: Vec<String> = session
        .panelists
        .iter()
        .map(|part| {
            let pos = issue.stances.get(&part.id).map(|stance| stance.pos);
            format!("{} {}", part_name(&part.id), position_tag(pos).0)
        })
        .collect();
    let shown_stances = |screen: &Discussion| {
        subtree_of(&screen.tree, screen.tree_host)
            .into_iter()
            .filter_map(|id| screen.tree.get::<Tag>(id).map(|tag| tag.text().to_owned()))
            .filter(|label| stances.contains(label))
            .collect::<Vec<_>>()
    };
    assert!(shown_stances(&screen).is_empty());
    assert!(
        labels_under(&screen.tree, screen.tree_host)
            .iter()
            .any(|label| label.contains("賛成 ") || label.contains("反対 "))
    );
    screen.run(Action::Filter(i("B")), &mut text);
    assert_eq!(shown_stances(&screen), stances);
    screen.run(Action::ClearFilter, &mut text);
    assert!(shown_stances(&screen).is_empty());
}

#[test]
fn a_filter_on_an_issue_that_is_gone_falls_back() {
    let (mut screen, mut text) = laid_out();
    screen.run(Action::Filter(i("D")), &mut text);
    let mut session = (**screen.session.as_ref().unwrap()).clone();
    session.issues.issues.retain(|issue| issue.id != i("D"));
    session.rev += 1;
    screen.session = Some(std::sync::Arc::new(session));
    screen.rebuild(&mut text);
    assert_eq!(screen.filter, None);
}

// ── Receipts ────────────────────────────────────────────────────────────────

#[test]
fn the_brief_bar_shows_each_recipients_delivery() {
    let (screen, _text) = laid_out();
    let round = screen.session.as_ref().unwrap().current_round().unwrap();
    let state = |part: &str| Delivery::of(&round.brief(&p(part)).unwrap().receipt);
    assert_eq!(state("claude"), Delivery::Replied);
    assert_eq!(state("codex"), Delivery::Started);
    assert_eq!(state("agy"), Delivery::Sent);
    // No failure, no retry button.
    assert!(!has_widget_for(&screen, &Action::Retry));
}

#[test]
fn a_failed_brief_offers_a_retry() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = crate::demo::session();
    let round = session.rounds.last_mut().unwrap();
    round.briefs[2].receipt.failed = Some("pane gone".into());
    assert_eq!(Delivery::of(&round.briefs[2].receipt), Delivery::Failed);
    h.deliver(Some(session));
    let retry = widget_for(&h.screen, &Action::Retry);
    click(&mut h.screen, &mut h.text, retry);
    assert_eq!(h.drain(), vec![Command::Retry]);
}

#[test]
fn no_retry_is_offered_when_the_engine_would_refuse_it() {
    use discussion::model::types::Phase;
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    // A panelist failed, the others replied, and the moderator is
    // summarizing: the engine retries only the moderator's brief now.
    let mut session = crate::demo::session();
    let round = session.rounds.last_mut().unwrap();
    round.briefs[2].receipt.failed = Some("pane gone".into());
    round.phase = Phase::Summarizing;
    h.deliver(Some(session.clone()));
    assert!(!has_widget_for(&h.screen, &Action::Retry));
    // Nor once the round is closed.
    session.rounds.last_mut().unwrap().phase = Phase::Closed;
    session.rev += 1;
    h.deliver(Some(session));
    assert!(!has_widget_for(&h.screen, &Action::Retry));
}

// ── Debates ─────────────────────────────────────────────────────────────────

#[test]
fn only_contested_issues_get_a_debate_button() {
    let (screen, _text) = laid_out();
    assert!(has_widget_for(&screen, &Action::DraftDebate(i("C"))));
    for issue in ["A", "B", "B1", "D"] {
        assert!(
            !has_widget_for(&screen, &Action::DraftDebate(i(issue))),
            "{issue}"
        );
    }
}

#[test]
fn a_drafted_debate_takes_sides_from_stances_and_can_swap_them() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    let sword = widget_for(&h.screen, &Action::DraftDebate(i("C")));
    click(&mut h.screen, &mut h.text, sword);
    let Center::Debate(view) = h.screen.center.clone() else {
        panic!("not in debate mode");
    };
    let session = h.screen.session.clone().unwrap();
    // agy is for C, codex against; claude took no stance.
    assert_eq!(
        view.sides(&session),
        Some((vec![p("agy")], vec![p("codex")]))
    );
    // Each side shows the message its member took the stance in.
    let [pro, mid, con] = debate::columns(&session, &view);
    assert_eq!(pro.len(), 1);
    assert!(mid.is_empty());
    assert_eq!(con[0].author, Author::Part(p("codex")));

    let swap = widget_for(&h.screen, &Action::SwapSides);
    click(&mut h.screen, &mut h.text, swap);
    let confirm = widget_for(&h.screen, &Action::ConfirmDebate);
    click(&mut h.screen, &mut h.text, confirm);
    assert_eq!(
        h.drain(),
        vec![Command::StartDebate {
            issue: i("C"),
            pro: vec![p("codex")],
            con: vec![p("agy")],
        }]
    );
}

#[test]
fn a_debate_with_an_empty_side_is_not_sent() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    // D has one stance only.
    h.screen.run(Action::DraftDebate(i("D")), &mut h.text);
    h.screen.run(Action::ConfirmDebate, &mut h.text);
    assert!(h.drain().is_empty());
    assert_eq!(h.screen.toasts.len(), 1, "{:?}", h.screen.toasts);
}

fn with_proposal() -> Session {
    let mut session = crate::demo::session();
    session.debates.push(Debate {
        id: DebateId::new("d2"),
        issue: i("C"),
        pro: vec![p("agy")],
        con: vec![p("codex")],
        max_exchanges: 2,
        status: DebateStatus::Proposed,
        turns: Vec::new(),
        verdict: None,
    });
    session.rev += 1;
    session
}

#[test]
fn a_proposed_debate_comes_up_and_is_approved_with_swapped_sides() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    assert_eq!(h.screen.center, Center::Chat, "an ended debate stays down");
    h.deliver(Some(with_proposal()));
    assert_eq!(
        h.screen.center,
        Center::Debate(DebateView::of(DebateId::new("d2")))
    );
    // While it waits, no other debate can be drafted.
    assert!(!has_widget_for(&h.screen, &Action::DraftDebate(i("C"))));

    h.screen.run(Action::SwapSides, &mut h.text);
    h.screen.prepare(window(), &mut h.text);
    let confirm = widget_for(&h.screen, &Action::ConfirmDebate);
    click(&mut h.screen, &mut h.text, confirm);
    assert_eq!(
        h.drain(),
        vec![Command::ApproveDebate {
            id: DebateId::new("d2"),
            pro: vec![p("codex")],
            con: vec![p("agy")],
        }]
    );
}

#[test]
fn a_proposed_debate_can_be_declined_and_left_from_the_banner() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(with_proposal()));
    h.screen.run(Action::CancelDebate, &mut h.text);
    assert_eq!(
        h.drain(),
        vec![Command::DeclineDebate {
            id: DebateId::new("d2")
        }]
    );
    assert_eq!(h.screen.center, Center::Chat);
    // The next snapshot (still proposed) does not force it back up, and the
    // chat banner leads to it.
    let mut again = with_proposal();
    again.rev += 1;
    h.deliver(Some(again));
    assert_eq!(h.screen.center, Center::Chat);
    assert!(has_widget_for(
        &h.screen,
        &Action::ShowDebate(DebateId::new("d2"))
    ));
}

#[test]
fn an_ended_debate_shows_sides_moderator_and_verdict() {
    let (mut screen, mut text) = laid_out();
    let id = DebateId::new("d1");
    screen.run(Action::ShowDebate(id.clone()), &mut text);
    let session = screen.session.clone().unwrap();
    let Center::Debate(view) = &screen.center else {
        panic!("not in debate mode");
    };
    assert!(!view.editable(&session));
    assert!(has_widget_for(&screen, &Action::BackToChat));
    assert!(!has_widget_for(&screen, &Action::SwapSides));
    let [pro, mid, con] = debate::columns(&session, view);
    let authors = |ms: &[&Message]| -> BTreeSet<String> {
        ms.iter()
            .filter(|m| m.kind == MsgKind::Argument)
            .map(|m| author_name(&m.author))
            .collect()
    };
    assert_eq!(authors(&pro), BTreeSet::from(["codex".to_owned()]));
    assert_eq!(authors(&con), BTreeSet::from(["claude".to_owned()]));
    assert!(mid.iter().any(|m| m.kind == MsgKind::Verdict));
    assert!(mid.iter().any(|m| m.author == Author::Part(p("agy"))));
    // Every debate message lands in exactly one column.
    let total = session
        .messages
        .iter()
        .filter(|m| m.debate.as_ref() == Some(&id))
        .count();
    assert_eq!(pro.len() + mid.len() + con.len(), total);

    screen.run(Action::BackToChat, &mut text);
    assert_eq!(screen.center, Center::Chat);
}

#[test]
fn the_brief_of_an_ended_debates_round_says_the_debate_has_ended() {
    let mut screen = Discussion::demo_held();
    let mut text = TextStore::new(Default::default());
    screen.prepare(window(), &mut text);
    let session = screen.session.clone().unwrap();
    let round = session.current_round().unwrap();
    let RoundKind::Debate(id) = &round.kind else {
        panic!("the held demo stops after a debate's round");
    };
    assert_eq!(session.debate(id).unwrap().status, DebateStatus::Closed);
    let shown = labels_under(&screen.tree, screen.center_host);
    let at = shown
        .iter()
        .position(|l| l == "論点 B の討論:")
        .unwrap_or_else(|| panic!("{shown:?}"));
    assert_eq!(shown[at + 1], "終了", "{shown:?}");
    assert!(!shown.iter().any(|l| l.contains("討論中")), "{shown:?}");
}

#[test]
fn a_running_debate_is_named_with_one_word_in_the_banner_and_its_view() {
    let mut session = crate::demo::session();
    session.debates[0].status = DebateStatus::Active;
    let id = session.debates[0].id.clone();
    let mut screen = Discussion::of_snapshot(Snapshot {
        link: Link::Live,
        session: Some(Arc::new(session)),
    });
    let mut text = TextStore::new(Default::default());
    screen.run(Action::ShowChat, &mut text);
    screen.prepare(window(), &mut text);
    let banner = labels_under(&screen.tree, screen.center_host);
    assert!(banner.iter().any(|l| l == "進行中"), "{banner:?}");
    screen.run(Action::ShowDebate(id), &mut text);
    screen.prepare(window(), &mut text);
    let view = labels_under(&screen.tree, screen.center_host);
    assert!(view.iter().any(|l| l == "進行中"), "{view:?}");
    for shown in [banner, view] {
        assert!(!shown.iter().any(|l| l.contains("討論中")), "{shown:?}");
    }
}

// ── Composer ────────────────────────────────────────────────────────────────

struct Harness {
    screen: Discussion,
    text: TextStore,
    feed: TestFeed,
}

impl Harness {
    /// A live screen on which every agent kind is installed.
    fn new(channel: crate::live::Channel, feed: TestFeed) -> Self {
        feed.installed.send(Installed::all()).unwrap();
        Self::pending(channel, feed)
    }

    /// A live screen whose check for installed agents has not finished.
    fn pending(channel: crate::live::Channel, feed: TestFeed) -> Self {
        let mut h = Harness {
            screen: Discussion::live(channel),
            text: TextStore::new(Default::default()),
            feed,
        };
        h.screen.prepare(window(), &mut h.text);
        h
    }

    fn installed(&mut self, installed: Installed) {
        self.feed.installed.send(installed).unwrap();
        self.screen.prepare(window(), &mut self.text);
    }

    fn deliver(&mut self, session: Option<Session>) {
        self.feed
            .snapshots
            .send(Snapshot {
                link: Link::Live,
                session: session.map(std::sync::Arc::new),
            })
            .unwrap();
        self.screen.prepare(window(), &mut self.text);
    }

    fn drain(&self) -> Vec<Command> {
        self.feed.commands.try_iter().collect()
    }

    fn set_text(&mut self, area: WidgetId, body: &str) {
        let body = body.to_owned();
        self.screen
            .tree
            .update::<TextArea, _>(area, |a, cx| a.set_text(cx, body));
    }
}

#[test]
fn the_recipient_menu_lists_everyone_the_moderator_and_each_panelist() {
    let session = crate::demo::session();
    let labels: Vec<String> = composer::choices(&session)
        .into_iter()
        .map(|(label, _)| label)
        .collect();
    assert_eq!(labels, ["全員", "Noa（司会）", "claude", "codex", "agy"]);
}

#[test]
fn an_intervention_goes_to_the_chosen_recipient_and_clears_once_logged() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let session = crate::demo::session();
    h.deliver(Some(session.clone()));
    let menu = h.screen.composer.recipients;
    h.screen
        .tree
        .update::<PopUpButton, _>(menu, |m, cx| m.set_selected(cx, 3));
    h.set_text(h.screen.composer.area, "  コストも見てください  ");
    let send = h.screen.composer.send;
    click(&mut h.screen, &mut h.text, send);
    assert_eq!(
        h.drain(),
        vec![Command::Intervene {
            to: vec![p("codex")],
            body: "コストも見てください".into(),
        }]
    );
    // Kept until the log has it.
    h.deliver(Some(session.clone()));
    assert_eq!(
        composer::text(&h.screen.tree, &h.screen.composer),
        "コストも見てください"
    );

    let mut logged = session;
    let mut message = logged.messages.last().unwrap().clone();
    message.id = logged.next_message_id(0);
    message.author = Author::User;
    message.kind = MsgKind::Intervention;
    message.to = vec![p("codex")];
    message.body = "コストも見てください".into();
    logged.messages.push(message);
    logged.rev += 1;
    h.deliver(Some(logged));
    assert_eq!(composer::text(&h.screen.tree, &h.screen.composer), "");
}

#[test]
fn an_empty_intervention_is_not_sent() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    h.screen.run(Action::Send, &mut h.text);
    assert!(h.drain().is_empty());
    assert_eq!(h.screen.toasts, ["介入の本文が空です"]);
}

// ── Start view ──────────────────────────────────────────────────────────────

#[test]
fn without_a_session_the_start_view_shows_and_starts_one() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(None);
    assert!(!h.screen.tree.is_hidden(h.screen.start.root));
    assert!(h.screen.tree.is_hidden(h.screen.meeting));

    let start = h.screen.start.start_button;
    click(&mut h.screen, &mut h.text, start);
    assert!(h.drain().is_empty(), "no topic yet");

    h.set_text(h.screen.start.topic, "テストの方針");
    let moderator = h.screen.start.moderator;
    h.screen
        .tree
        .update::<PopUpButton, _>(moderator, |m, cx| m.set_selected(cx, 1));
    let claude = h.screen.start.panel[0].remove;
    click(&mut h.screen, &mut h.text, claude);
    click(&mut h.screen, &mut h.text, start);
    assert_eq!(
        h.drain(),
        vec![Command::Start {
            auto: None,
            follow_up: None,
            topic: "テストの方針".into(),
            workdir: None,
            max_rounds: Some(5),
            moderator: AgentKind::Codex.into(),
            panel: vec![AgentKind::Codex.into(), AgentKind::Agy.into()],
        }]
    );

    // The session arrives: the meeting replaces the start view.
    h.deliver(Some(crate::demo::session()));
    assert!(h.screen.tree.is_hidden(h.screen.start.root));
    assert!(!h.screen.tree.is_hidden(h.screen.meeting));
}

#[test]
fn the_start_view_sends_each_agents_model_and_effort() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(None);
    h.set_text(h.screen.start.topic, "テストの方針");

    // Picking codex as moderator offers codex's models and levels.
    let moderator = h.screen.start.moderator;
    h.screen
        .tree
        .update::<PopUpButton, _>(moderator, |m, cx| m.set_selected(cx, 1));
    start::moderator_kind_changed(&mut h.screen.tree, &mut h.screen.start, &mut h.text);
    let setup = &h.screen.start.moderator_setup;
    let (model, effort) = (setup.model, setup.effort);
    let items = h
        .screen
        .tree
        .get::<ComboBox>(model)
        .unwrap()
        .items()
        .to_vec();
    assert_eq!(items, AgentKind::Codex.models());
    h.screen
        .tree
        .update::<ComboBox, _>(model, |c, cx| c.set_text(cx, " gpt-6.2-astra "));
    // 0 is the CLI default; codex's sixth level is ultra.
    h.screen
        .tree
        .update::<PopUpButton, _>(effort, |p, cx| p.set_selected(cx, 6));

    let claude = &h.screen.start.panel[0].setup;
    let (model, effort) = (claude.model, claude.effort);
    h.screen
        .tree
        .update::<ComboBox, _>(model, |c, cx| c.set_text(cx, "opus"));
    h.screen
        .tree
        .update::<PopUpButton, _>(effort, |p, cx| p.set_selected(cx, 3));

    let start = h.screen.start.start_button;
    click(&mut h.screen, &mut h.text, start);
    let setup = |model: Option<&str>, effort: Option<&str>| AgentSetup {
        model: model.map(Into::into),
        effort: effort.map(Into::into),
    };
    assert_eq!(
        h.drain(),
        vec![Command::Start {
            auto: None,
            follow_up: None,
            topic: "テストの方針".into(),
            workdir: None,
            max_rounds: Some(5),
            moderator: AgentChoice {
                kind: AgentKind::Codex,
                setup: setup(Some("gpt-6.2-astra"), Some("ultra")),
            },
            panel: vec![
                AgentChoice {
                    kind: AgentKind::Claude,
                    setup: setup(Some("opus"), Some("high")),
                },
                AgentKind::Codex.into(),
                AgentKind::Agy.into(),
            ],
        }]
    );
}

fn panel_kinds(h: &Harness) -> Vec<AgentKind> {
    start::read(&h.screen.tree, &h.screen.start)
        .panel
        .iter()
        .map(|c| c.kind)
        .collect()
}

fn note_of(h: &Harness) -> Vec<String> {
    labels_under(&h.screen.tree, h.screen.start.note)
}

#[test]
fn the_panel_takes_one_to_six_panelists_and_a_kind_more_than_once() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(None);
    assert_eq!(panel_kinds(&h), AgentKind::ALL);
    // Adding repeats the last row's kind, up to the limit.
    while h.screen.tree.is_enabled(h.screen.start.add_row) {
        let add = widget_for(&h.screen, &Action::AddPanelRow);
        click(&mut h.screen, &mut h.text, add);
    }
    assert_eq!(h.screen.start.panel.len(), MAX_PANEL);
    assert_eq!(panel_kinds(&h)[3..], [AgentKind::Agy; 3]);
    h.screen.run(Action::AddPanelRow, &mut h.text);
    assert_eq!(h.screen.start.panel.len(), MAX_PANEL);
    // Removing stops at one.
    while h.screen.start.panel.len() > 1 {
        let remove = widget_for(&h.screen, &Action::RemovePanelRow(0));
        click(&mut h.screen, &mut h.text, remove);
    }
    assert!(!h.screen.tree.is_enabled(h.screen.start.panel[0].remove));
    h.screen.run(Action::RemovePanelRow(0), &mut h.text);
    assert_eq!(panel_kinds(&h), [AgentKind::Agy]);
    assert!(h.screen.tree.is_enabled(h.screen.start.add_row));

    h.set_text(h.screen.start.topic, "x");
    for _ in 0..2 {
        h.screen.run(Action::AddPanelRow, &mut h.text);
    }
    h.screen.run(Action::Start, &mut h.text);
    assert!(matches!(
        &h.drain()[..],
        [Command::Start { panel, .. }] if *panel == vec![AgentKind::Agy.into(); 3]
    ));
}

#[test]
fn the_agent_menus_offer_only_the_installed_kinds() {
    let (channel, feed) = test_channel();
    let mut h = Harness::pending(channel, feed);
    h.deliver(None);
    h.installed(Installed::Found(vec![AgentKind::Codex, AgentKind::Agy]));
    let only = [AgentKind::Codex, AgentKind::Agy];
    assert_eq!(h.screen.start.available, only);
    // One row per installed kind; the moderator falls back to the first
    // installed kind, without a toast for the untouched defaults.
    assert_eq!(panel_kinds(&h), only);
    let form = start::read(&h.screen.tree, &h.screen.start);
    assert_eq!(form.moderator, AgentKind::Codex.into());
    assert!(h.screen.toasts.is_empty());
    assert_eq!(note_of(&h), ["議題を入力してください"]);
    assert!(h.screen.tree.is_enabled(h.screen.start.start_button));

    // Each menu has the two kinds: a third entry cannot be picked, and an
    // index means a kind of the installed list, not of every kind.
    let moderator = h.screen.start.moderator;
    let row = h.screen.start.panel[0].kind;
    for menu in [moderator, row] {
        h.screen
            .tree
            .update::<PopUpButton, _>(menu, |m, cx| m.set_selected(cx, 2));
        assert_eq!(
            h.screen.tree.get::<PopUpButton>(menu).unwrap().selected(),
            0
        );
        h.screen
            .tree
            .update::<PopUpButton, _>(menu, |m, cx| m.set_selected(cx, 1));
    }
    start::moderator_kind_changed(&mut h.screen.tree, &mut h.screen.start, &mut h.text);
    assert!(start::row_kind_changed(
        &mut h.screen.tree,
        &mut h.screen.start,
        row,
        &mut h.text
    ));
    let model = h.screen.start.panel[0].setup.model;
    let items = h
        .screen
        .tree
        .get::<ComboBox>(model)
        .unwrap()
        .items()
        .to_vec();
    assert_eq!(items, AgentKind::Agy.models());
    let form = start::read(&h.screen.tree, &h.screen.start);
    assert_eq!(form.moderator, AgentKind::Agy.into());
    assert_eq!(panel_kinds(&h), [AgentKind::Agy, AgentKind::Agy]);

    // A running discussion offers only the installed kinds to implement.
    let mut session = crate::demo::session();
    session.workdir = Some(std::path::PathBuf::from("/repo"));
    h.deliver(Some(session));
    assert!(!has_widget_for(
        &h.screen,
        &Action::Implement(AgentKind::Claude)
    ));
    for kind in only {
        assert!(has_widget_for(&h.screen, &Action::Implement(kind)));
    }
}

#[test]
fn filling_the_form_leaves_out_agents_that_are_not_installed() {
    let (channel, feed) = test_channel();
    let mut h = Harness::pending(channel, feed);
    h.deliver(None);
    h.installed(Installed::Found(vec![AgentKind::Claude, AgentKind::Agy]));
    let opus = AgentChoice {
        kind: AgentKind::Claude,
        setup: AgentSetup {
            model: Some("opus".into()),
            effort: Some("high".into()),
        },
    };
    let codex = AgentChoice {
        kind: AgentKind::Codex,
        setup: AgentSetup {
            model: Some("gpt-6-luna".into()),
            effort: None,
        },
    };
    let panel = [
        codex.clone(),
        opus.clone(),
        AgentKind::Codex.into(),
        AgentKind::Agy.into(),
    ];
    let dropped = start::fill_agents(
        &mut h.screen.tree,
        &mut h.screen.start,
        &codex,
        &panel,
        &mut h.text,
    );
    assert_eq!(dropped, [AgentKind::Codex]);
    assert_eq!(
        start::excluded_note(&dropped),
        "インストールされていないため除外: codex"
    );
    let form = start::read(&h.screen.tree, &h.screen.start);
    assert_eq!(form.moderator, AgentKind::Claude.into());
    assert_eq!(form.panel, [opus.clone(), AgentKind::Agy.into()]);

    // Nothing of the panel left: one of the first installed kind.
    let fitted = start::fit(&opus, std::slice::from_ref(&codex), &[AgentKind::Agy]);
    assert_eq!(fitted.moderator, AgentKind::Agy.into());
    assert_eq!(fitted.panel, [AgentKind::Agy.into()]);
    assert_eq!(fitted.dropped, [AgentKind::Claude, AgentKind::Codex]);
    // More than the limit: the first six stay.
    let many = vec![opus.clone(); MAX_PANEL + 2];
    assert_eq!(
        start::fit(&opus, &many, &[AgentKind::Claude]).panel.len(),
        MAX_PANEL
    );
}

#[test]
fn agents_picked_before_the_check_ends_are_left_out_with_a_note() {
    let (channel, feed) = test_channel();
    let mut h = Harness::pending(channel, feed);
    h.deliver(None);
    let moderator = h.screen.start.moderator;
    h.screen
        .tree
        .update::<PopUpButton, _>(moderator, |m, cx| m.set_selected(cx, 1));
    h.installed(Installed::Found(vec![AgentKind::Claude, AgentKind::Agy]));
    assert_eq!(h.screen.toasts, ["インストールされていないため除外: codex"]);
    let form = start::read(&h.screen.tree, &h.screen.start);
    assert_eq!(form.moderator, AgentKind::Claude.into());
    assert_eq!(panel_kinds(&h), [AgentKind::Claude, AgentKind::Agy]);
}

#[test]
fn starting_waits_for_the_check_and_needs_an_installed_agent() {
    let (channel, feed) = test_channel();
    let mut h = Harness::pending(channel, feed);
    h.deliver(None);
    h.set_text(h.screen.start.topic, "x");
    let start = h.screen.start.start_button;
    assert!(!h.screen.tree.is_enabled(start));
    assert_eq!(
        note_of(&h),
        ["インストール済みのエージェントを確認しています…"]
    );
    h.screen.run(Action::Start, &mut h.text);
    assert!(h.drain().is_empty());

    h.installed(Installed::Found(Vec::new()));
    assert!(!h.screen.tree.is_enabled(h.screen.start.start_button));
    assert!(!h.screen.tree.is_enabled(h.screen.start.add_row));
    assert!(h.screen.start.panel.is_empty());
    assert_eq!(
        note_of(&h),
        ["claude / codex / agy のいずれもログインシェルの PATH に見つかりません"]
    );
    h.screen.run(Action::Start, &mut h.text);
    assert!(h.drain().is_empty());
    assert!(h.screen.toasts.is_empty());

    // A check that could not tell offers every kind.
    let (channel, feed) = test_channel();
    let mut h = Harness::pending(channel, feed);
    h.deliver(None);
    h.installed(Installed::Unknown("10 秒以内に終わりませんでした".into()));
    assert!(h.screen.tree.is_enabled(h.screen.start.start_button));
    assert_eq!(h.screen.start.available, AgentKind::ALL);
    assert_eq!(panel_kinds(&h), AgentKind::ALL);
    assert_eq!(
        note_of(&h),
        [
            "インストール済みエージェントを確認できませんでした（10 秒以内に終わりませんでした）。すべて表示しています",
            "議題を入力してください",
        ]
    );
}

#[test]
fn the_demo_takes_every_agent_as_installed() {
    let mut screen = Discussion::demo_start();
    screen.prepare(window(), &mut TextStore::new(Default::default()));
    assert!(screen.tree.is_enabled(screen.start.start_button));
    assert_eq!(screen.start.available, AgentKind::ALL);
}

// ── Stored discussions ──────────────────────────────────────────────────────

impl Harness {
    fn deliver_with(&mut self, link: Link, session: Option<Session>) {
        self.feed
            .snapshots
            .send(Snapshot {
                link,
                session: session.map(std::sync::Arc::new),
            })
            .unwrap();
        self.screen.prepare(window(), &mut self.text);
    }

    fn list(&mut self, history: Vec<discussion::store::Summary>) {
        self.feed
            .history
            .send(std::sync::Arc::new(history))
            .unwrap();
        self.screen.prepare(window(), &mut self.text);
    }
}

fn demo_dir(id: &str) -> std::path::PathBuf {
    std::path::PathBuf::from("/demo/discussions").join(id)
}

#[test]
fn the_start_view_lists_stored_discussions_to_open_or_resume() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(None);
    h.list(crate::demo::history());
    // Each readable one opens read-only; only the one still going resumes;
    // the damaged one offers neither.
    for id in ["disc-demo-3", "disc-demo-1"] {
        assert!(
            has_widget_for(&h.screen, &Action::Open(demo_dir(id))),
            "{id}"
        );
    }
    assert!(has_widget_for(
        &h.screen,
        &Action::Resume(demo_dir("disc-demo-3"))
    ));
    assert!(!has_widget_for(
        &h.screen,
        &Action::Resume(demo_dir("disc-demo-1"))
    ));
    assert!(!has_widget_for(
        &h.screen,
        &Action::Open(demo_dir("disc-demo-2"))
    ));

    let open = widget_for(&h.screen, &Action::Open(demo_dir("disc-demo-1")));
    click(&mut h.screen, &mut h.text, open);
    let resume = widget_for(&h.screen, &Action::Resume(demo_dir("disc-demo-3")));
    click(&mut h.screen, &mut h.text, resume);
    assert_eq!(
        h.drain(),
        vec![
            Command::Open {
                dir: demo_dir("disc-demo-1")
            },
            Command::Resume {
                dir: demo_dir("disc-demo-3")
            },
        ]
    );
}

#[test]
fn the_list_sent_at_launch_with_the_first_snapshot_is_shown() {
    // At launch the live channel sends the list and the start view's
    // snapshot (no session, still connecting) before the window polls,
    // so both arrive in the same poll.
    let (channel, feed) = test_channel();
    feed.history
        .send(std::sync::Arc::new(crate::demo::history()))
        .unwrap();
    feed.snapshots
        .send(Snapshot {
            link: Link::Connecting,
            session: None,
        })
        .unwrap();
    let h = Harness::new(channel, feed);
    assert!(has_widget_for(
        &h.screen,
        &Action::Open(demo_dir("disc-demo-1"))
    ));
}

#[test]
fn an_empty_history_says_so_and_still_starts() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(None);
    h.list(Vec::new());
    assert!(
        !h.screen
            .actions
            .iter()
            .any(|(_, a)| matches!(a, Action::Open(_) | Action::Resume(_)))
    );
    let shown = labels_under(&h.screen.tree, h.screen.start.history);
    assert!(
        shown
            .iter()
            .any(|l| l.starts_with("保存された議論はまだありません")),
        "{shown:?}"
    );
    h.set_text(h.screen.start.topic, "最初の議題");
    let start = h.screen.start.start_button;
    click(&mut h.screen, &mut h.text, start);
    assert!(matches!(&h.drain()[..], [Command::Start { topic, .. }] if topic == "最初の議題"));
}

/// Every label's text in `root`'s subtree, in tree order.
fn labels_under(tree: &UiTree, root: WidgetId) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if let Some(label) = tree.get::<Label>(id) {
            out.push(label.text().to_owned());
        }
        stack.extend(tree.children(id).iter().rev());
    }
    out
}

/// Every widget in `root`'s subtree.
fn subtree_of(tree: &UiTree, root: WidgetId) -> Vec<WidgetId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        out.push(id);
        stack.extend(tree.children(id).iter().rev());
    }
    out
}

#[test]
fn a_stored_discussion_shows_read_only_without_controls() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(None);
    h.list(crate::demo::history());
    let open = widget_for(&h.screen, &Action::Open(demo_dir("disc-demo-1")));
    click(&mut h.screen, &mut h.text, open);
    h.drain();
    // A failed brief, an issue that could be debated, a working directory:
    // live, each would offer a control.
    let mut session = crate::demo::session();
    session.workdir = Some(std::path::PathBuf::from("/repo"));
    session.rounds.last_mut().unwrap().briefs[0].receipt.failed = Some("gone".into());
    session.closed = true;
    h.deliver_with(Link::Stored(demo_dir("disc-demo-1")), Some(session));
    open_tools(&mut h.screen, &mut h.text);
    assert!(!h.screen.tree.is_hidden(h.screen.meeting));
    assert_eq!(status_badges(&h.screen)[0], "閲覧専用");
    for action in h.screen.actions.iter().map(|(_, a)| a) {
        assert!(!action.acts_on_session(), "{action:?} offered read-only");
    }
    assert!(h.screen.tree.is_hidden(h.screen.composer.root));
    // Reading stays: filters, the map, copying the result.
    assert!(has_widget_for(&h.screen, &Action::Filter(i("B"))));
    assert!(has_widget_for(&h.screen, &Action::CopyResult));
    // Ended: nothing to resume; it can be left for a new discussion.
    assert!(
        !h.screen
            .actions
            .iter()
            .any(|(_, a)| matches!(a, Action::Resume(_)))
    );
    let new = widget_for(&h.screen, &Action::NewDiscussion);
    click(&mut h.screen, &mut h.text, new);
    assert_eq!(h.drain(), vec![Command::NewDiscussion]);
}

#[test]
fn an_unfinished_stored_discussion_can_be_resumed_from_its_view() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(None);
    h.list(crate::demo::history());
    let open = widget_for(&h.screen, &Action::Open(demo_dir("disc-demo-3")));
    click(&mut h.screen, &mut h.text, open);
    h.drain();
    h.deliver_with(
        Link::Stored(demo_dir("disc-demo-3")),
        Some(crate::demo::session()),
    );
    assert!(!has_widget_for(&h.screen, &Action::Close));
    let resume = widget_for(&h.screen, &Action::Resume(demo_dir("disc-demo-3")));
    click(&mut h.screen, &mut h.text, resume);
    assert_eq!(
        h.drain(),
        vec![Command::Resume {
            dir: demo_dir("disc-demo-3")
        }]
    );
    // Resumed, the runner's session is live again: the controls are back.
    h.deliver(Some(crate::demo::session()));
    assert!(has_widget_for(&h.screen, &Action::Close));
    assert!(!h.screen.tree.is_hidden(h.screen.composer.root));
}

#[test]
fn a_new_discussion_returns_to_the_start_view_with_a_fresh_form_state() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let session = crate::demo::session();
    // The first discussion is started from the form.
    h.deliver(None);
    h.set_text(h.screen.start.topic, "最初の議題");
    let workdir = std::env::temp_dir().display().to_string();
    let field = h.screen.start.workdir;
    h.screen
        .tree
        .update::<noa_gpui_core::widgets::TextField, _>(field, |f, cx| {
            f.set_text(cx, workdir.clone())
        });
    let start = h.screen.start.start_button;
    click(&mut h.screen, &mut h.text, start);
    assert!(matches!(&h.drain()[..], [Command::Start { topic, .. }] if topic == "最初の議題"));
    h.deliver(Some(session.clone()));
    h.screen.run(Action::Filter(i("B")), &mut h.text);
    h.screen.prepare(window(), &mut h.text);
    open_tools(&mut h.screen, &mut h.text);
    let new = widget_for(&h.screen, &Action::NewDiscussion);
    click(&mut h.screen, &mut h.text, new);
    assert_eq!(h.drain(), vec![Command::NewDiscussion]);
    // The live layer stops the runner, then lists and shows the start view.
    h.list(crate::demo::history());
    h.deliver(None);
    assert!(!h.screen.tree.is_hidden(h.screen.start.root));
    assert!(h.screen.tree.is_hidden(h.screen.meeting));
    assert_eq!(h.screen.filter, None);
    // The topic is cleared for the next discussion; the settings stay.
    let form = start::read(&h.screen.tree, &h.screen.start);
    assert_eq!(form.topic, "");
    assert_eq!(form.workdir, workdir);
    assert!(has_widget_for(
        &h.screen,
        &Action::Open(demo_dir("disc-demo-1"))
    ));
    // And a new start goes out as the first one did.
    h.set_text(h.screen.start.topic, "次の議題");
    let start = h.screen.start.start_button;
    click(&mut h.screen, &mut h.text, start);
    assert!(matches!(&h.drain()[..], [Command::Start { topic, .. }] if topic == "次の議題"));
    // The same session shown again later is built afresh.
    h.deliver(Some(session));
    assert!(!h.screen.tree.is_hidden(h.screen.meeting));
}

#[test]
fn stored_dates_and_round_counts_read_plainly() {
    use crate::ui::start::{date_label, rounds_label};
    assert_eq!(date_label(0), "1970-01-01 00:00");
    // 2026-11-23 14:05:59 UTC.
    assert_eq!(date_label(1_795_442_759), "2026-11-23 14:05");
    assert_eq!(date_label(951_782_400), "2000-02-29 00:00");
    assert_eq!(rounds_label(3, Some(5)), "3 / 5 ラウンド");
    assert_eq!(rounds_label(2, None), "2 ラウンド");
}

// ── Jumping to a pane ───────────────────────────────────────────────────────

#[test]
fn a_receipt_tag_or_an_agents_name_focuses_its_pane() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let session = crate::demo::session();
    h.deliver(Some(session.clone()));
    let round = session.current_round().unwrap();
    // One link per receipt in the brief bar, the moderator's included.
    for brief in round.briefs.iter().chain(&round.moderator_brief) {
        assert!(has_widget_for(&h.screen, &Action::Focus(brief.to.clone())));
    }
    let codex = h
        .screen
        .actions
        .iter()
        .find(|(_, a)| *a == Action::Focus(p("codex")))
        .map(|(id, _)| *id)
        .unwrap();
    click(&mut h.screen, &mut h.text, codex);
    assert_eq!(h.drain(), vec![Command::Focus { part: p("codex") }]);
    // Every agent's message names a link too; the user's own does not.
    let links = h
        .screen
        .actions
        .iter()
        .filter(|(_, a)| matches!(a, Action::Focus(_)))
        .count();
    let briefs = round.briefs.len() + usize::from(round.moderator_brief.is_some());
    let agent_messages = chat::visible(&session, None)
        .iter()
        .filter(|m| matches!(m.author, Author::Part(_)))
        .count();
    assert_eq!(links, briefs + agent_messages);
}

#[test]
fn a_stored_discussion_has_no_panes_to_jump_to() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver_with(
        Link::Stored(demo_dir("disc-demo-1")),
        Some(crate::demo::session()),
    );
    assert!(
        !h.screen
            .actions
            .iter()
            .any(|(_, a)| matches!(a, Action::Focus(_)))
    );
}

#[test]
fn the_demo_only_says_which_pane_it_would_show() {
    let (mut screen, mut text) = laid_out();
    screen.run(Action::Focus(p(MODERATOR_ID)), &mut text);
    assert_eq!(screen.toasts, ["デモ: Noa のペインを表示します"]);
}

// ── Holding and extending ───────────────────────────────────────────────────

fn limited(mut session: Session, max: RoundNo) -> Session {
    session.max_rounds = Some(max);
    session.user_max_rounds = Some(max);
    // Another rev, as the log would have: the panes are built anew.
    session.rev += 100;
    session
}

#[test]
fn the_hold_toggle_sends_the_other_state() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = crate::demo::session();
    h.deliver(Some(session.clone()));
    assert!(!has_widget_for(&h.screen, &Action::Continue));
    let hold = widget_for(&h.screen, &Action::SetHold(true));
    click(&mut h.screen, &mut h.text, hold);
    assert_eq!(h.drain(), vec![Command::SetHold { hold: true }]);
    session.hold = true;
    session.rev += 1;
    h.deliver(Some(session));
    // Held mid-round: nothing to continue yet.
    assert!(has_widget_for(&h.screen, &Action::SetHold(false)));
    assert!(!has_widget_for(&h.screen, &Action::Continue));
}

fn hold_switch(screen: &Discussion) -> (WidgetId, bool) {
    let (id, _) = screen
        .actions
        .iter()
        .find(|(_, a)| matches!(a, Action::SetHold(_)))
        .expect("the hold switch");
    let on = screen.tree.get::<Switch>(*id).unwrap().is_on();
    (*id, on)
}

#[test]
fn the_hold_switch_shows_what_was_asked_until_the_session_answers() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = crate::demo::session();
    h.deliver(Some(session.clone()));
    let (switch, on) = hold_switch(&h.screen);
    assert!(!on);
    click(&mut h.screen, &mut h.text, switch);
    assert_eq!(h.drain(), vec![Command::SetHold { hold: true }]);
    assert!(hold_switch(&h.screen).1);
    session.hold = true;
    session.rev += 1;
    h.deliver(Some(session.clone()));
    let (switch, on) = hold_switch(&h.screen);
    assert!(on);
    click(&mut h.screen, &mut h.text, switch);
    assert_eq!(h.drain(), vec![Command::SetHold { hold: false }]);
    assert!(!hold_switch(&h.screen).1);
    h.deliver(Some(session));
    assert!(hold_switch(&h.screen).1);
}

#[test]
fn the_hold_switch_reads_out_the_state_it_shows_before_and_after_the_answer() {
    let on = "ラウンドごとに停止: オン。司会の要約のあと、次のラウンドを始める前に止まります";
    let off = "ラウンドごとに停止: オフ。ラウンドを続けて進めます";
    let reading = |screen: &Discussion| {
        let (id, shown) = hold_switch(screen);
        (shown, screen.tree.accessible_label(id).unwrap().to_owned())
    };
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    assert_eq!(reading(&h.screen), (false, off.to_owned()));
    let (switch, _) = hold_switch(&h.screen);
    click(&mut h.screen, &mut h.text, switch);
    assert_eq!(reading(&h.screen), (true, on.to_owned()));
    let (switch, _) = hold_switch(&h.screen);
    click(&mut h.screen, &mut h.text, switch);
    assert_eq!(reading(&h.screen), (false, off.to_owned()));
    let (switch, _) = hold_switch(&h.screen);
    click(&mut h.screen, &mut h.text, switch);
    assert_eq!(reading(&h.screen), (true, on.to_owned()));
    h.feed
        .notices
        .send("議論が始まっていません".to_owned())
        .unwrap();
    h.screen.prepare(window(), &mut h.text);
    assert_eq!(reading(&h.screen), (false, off.to_owned()));
}

#[test]
fn two_hold_toggles_before_an_answer_send_on_then_off() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    let (switch, on) = hold_switch(&h.screen);
    assert!(!on);
    click(&mut h.screen, &mut h.text, switch);
    assert!(hold_switch(&h.screen).1);
    let (switch, _) = hold_switch(&h.screen);
    click(&mut h.screen, &mut h.text, switch);
    assert_eq!(
        h.drain(),
        vec![
            Command::SetHold { hold: true },
            Command::SetHold { hold: false }
        ]
    );
    assert!(!hold_switch(&h.screen).1);
}

#[test]
fn a_refused_hold_toggle_from_the_runner_puts_the_switch_back_on_the_sessions_state() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    let (switch, _) = hold_switch(&h.screen);
    click(&mut h.screen, &mut h.text, switch);
    assert_eq!(h.drain(), vec![Command::SetHold { hold: true }]);
    assert!(hold_switch(&h.screen).1);
    h.feed
        .notices
        .send("議論が始まっていません".to_owned())
        .unwrap();
    h.screen.prepare(window(), &mut h.text);
    assert_eq!(h.screen.toasts.last().unwrap(), "議論が始まっていません");
    assert!(!hold_switch(&h.screen).1);
}

#[test]
fn a_stored_discussion_follows_the_other_windows_lock_while_it_is_shown() {
    let dir =
        std::env::temp_dir().join(format!("noa-discussion-ui-released-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = std::fs::File::create(dir.join(discussion::store::EVENTS_FILE)).unwrap();
    log.lock().unwrap();
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver_with(Link::Stored(dir.clone()), Some(crate::demo::session()));
    let sentence = |screen: &Discussion| {
        screen
            .tree
            .get::<Label>(screen.status.sentence)
            .unwrap()
            .text()
            .to_owned()
    };
    let running = "別のウィンドウで実行中です。この画面からは操作できません";
    assert_eq!(sentence(&h.screen), running);
    log.unlock().unwrap();
    h.screen.prepare(window(), &mut h.text);
    assert_eq!(sentence(&h.screen), "エージェントは動いていません");
    log.lock().unwrap();
    h.screen.prepare(window(), &mut h.text);
    assert_eq!(sentence(&h.screen), running);
    drop(log);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_refused_hold_toggle_leaves_the_switch_on_the_sessions_state() {
    let mut screen = Discussion::demo_held();
    let mut text = TextStore::new(Default::default());
    screen.prepare(window(), &mut text);
    let (switch, on) = hold_switch(&screen);
    assert!(on);
    screen.tree.set_focus(Some(switch));
    press(&mut screen, &mut text, noa_gpui_core::Key::Space);
    assert_eq!(screen.toasts, ["デモ表示では操作を送信できません"]);
    assert!(hold_switch(&screen).1);
    screen.prepare(window(), &mut text);
    let switch = screen.tree.window_rect(hold_switch(&screen).0).unwrap();
    let tree = &screen.tree;
    let toast_rects: Vec<_> = tree
        .overlays()
        .flat_map(|stack| tree.children(stack).iter())
        .filter(|&&id| tree.get::<noa_gpui_core::widgets::Toast>(id).is_some())
        .filter_map(|&id| tree.window_rect(id))
        .collect();
    assert_eq!(toast_rects.len(), 1);
    assert!(
        !toast_rects[0].intersects(&switch),
        "the toast {:?} covers the switch at {switch:?}",
        toast_rects[0]
    );
}

#[test]
fn a_stored_discussion_another_window_runs_does_not_say_nothing_runs_it() {
    let dir =
        std::env::temp_dir().join(format!("noa-discussion-ui-running-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = std::fs::File::create(dir.join(discussion::store::EVENTS_FILE)).unwrap();
    log.lock().unwrap();
    let running = Discussion::of_stored(dir.clone(), crate::demo::session());
    let sentence = |screen: &Discussion| {
        screen
            .tree
            .get::<Label>(screen.status.sentence)
            .unwrap()
            .text()
            .to_owned()
    };
    assert_eq!(status_badges(&running)[0], "閲覧専用");
    assert_eq!(
        sentence(&running),
        "別のウィンドウで実行中です。この画面からは操作できません"
    );
    log.unlock().unwrap();
    let idle = Discussion::of_stored(dir.clone(), crate::demo::session());
    assert_eq!(sentence(&idle), "エージェントは動いていません");
    drop(log);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn status_shown_whole(screen: &Discussion) -> bool {
    [screen.status.notice, screen.status.sentence]
        .into_iter()
        .map(|id| screen.tree.get::<Label>(id).unwrap())
        .all(|label| label.shown_text() == label.text())
}

#[test]
fn a_short_status_bar_moves_the_hold_switch_to_the_tools_and_takes_it_back() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::held()));
    let in_bar = |screen: &Discussion| {
        let (switch, _) = hold_switch(screen);
        screen.within(switch, screen.status_trailing)
    };
    assert!(in_bar(&h.screen));
    assert!(status_shown_whole(&h.screen));
    // Too short for the round's state, the switch and the next step: the
    // setting gives way, the state and the next round stay in the bar.
    let short = Size::new(400.0, 640.0);
    h.screen.prepare(short, &mut h.text);
    assert!(status_shown_whole(&h.screen), "the state is shown whole");
    assert!(has_widget_for(&h.screen, &Action::Continue));
    let next = widget_for(&h.screen, &Action::Continue);
    assert!(h.screen.within(next, h.screen.status_trailing));
    let (switch, on) = hold_switch(&h.screen);
    assert!(on);
    assert!(h.screen.within(switch, h.screen.tools_host));
    // Still there, and working, under 操作.
    h.screen.tools_open = true;
    h.screen.rebuild(&mut h.text);
    h.screen.prepare(short, &mut h.text);
    let (switch, _) = hold_switch(&h.screen);
    assert!(!h.screen.tree.is_hidden(h.screen.tools_host));
    click(&mut h.screen, &mut h.text, switch);
    assert_eq!(h.drain(), vec![Command::SetHold { hold: false }]);
    // A wide window has room for it again.
    h.screen.prepare(window(), &mut h.text);
    assert!(in_bar(&h.screen));
    assert!(status_shown_whole(&h.screen));
}

#[test]
fn a_held_discussion_offers_the_next_round_and_says_it_waits() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let session = crate::demo::held();
    assert!(session.waits_to_continue());
    h.deliver(Some(session.clone()));
    assert!(status_badges(&h.screen).contains(&"一時停止中".to_owned()));
    let go = widget_for(&h.screen, &Action::Continue);
    click(&mut h.screen, &mut h.text, go);
    assert_eq!(h.drain(), vec![Command::Continue]);
    // The composer stays: an intervention now reaches the next brief.
    assert!(!h.screen.tree.is_hidden(h.screen.composer.root));
    // Read-only, a stored held discussion offers neither.
    h.deliver_with(Link::Stored(demo_dir("disc-demo-1")), Some(session));
    assert!(!has_widget_for(&h.screen, &Action::Continue));
    assert!(
        !h.screen
            .actions
            .iter()
            .any(|(_, a)| matches!(a, Action::SetHold(_)))
    );
}

#[test]
fn more_rounds_are_offered_where_the_engine_takes_them() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    // No round limit: nothing to extend.
    h.deliver(Some(crate::demo::session()));
    assert!(!has_widget_for(&h.screen, &Action::Extend(1)));
    // Running with a limit: offered.
    let running = limited(crate::demo::session(), 8);
    h.deliver(Some(running.clone()));
    for by in EXTEND_BY {
        assert!(has_widget_for(&h.screen, &Action::Extend(by)));
    }
    open_tools(&mut h.screen, &mut h.text);
    let three = widget_for(&h.screen, &Action::Extend(3));
    click(&mut h.screen, &mut h.text, three);
    assert_eq!(h.drain(), vec![Command::Extend { by: 3 }]);
    // Ended early (round 5 of 8 was cut short): not offered.
    let mut early = running.clone();
    early.closed = true;
    early.rev += 1;
    h.deliver(Some(early));
    assert!(!has_widget_for(&h.screen, &Action::Extend(1)));
    // Ran out of rounds: offered, live and read-only (which resumes it).
    let mut ran_out = limited(crate::demo::held(), 4);
    ran_out.closed = true;
    ran_out.rev += 1;
    h.deliver(Some(ran_out.clone()));
    assert!(has_widget_for(&h.screen, &Action::Extend(1)));
    h.deliver_with(Link::Stored(demo_dir("disc-demo-1")), Some(ran_out));
    open_tools(&mut h.screen, &mut h.text);
    let one = widget_for(&h.screen, &Action::Extend(1));
    click(&mut h.screen, &mut h.text, one);
    assert_eq!(h.drain(), vec![Command::Extend { by: 1 }]);
    // A stored discussion still going is resumed instead.
    h.deliver_with(
        Link::Stored(demo_dir("disc-demo-1")),
        Some(limited(running, 8)),
    );
    assert!(!has_widget_for(&h.screen, &Action::Extend(1)));
}

#[test]
fn every_status_control_fits_the_smallest_window() {
    let (w, h_) = MIN_WINDOW;
    let size = Size::new(w as f32, h_ as f32);
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = limited(crate::demo::held(), 9);
    session.workdir = Some(std::path::PathBuf::from("/repo"));
    h.deliver(Some(session));
    h.screen.prepare(size, &mut h.text);
    assert!(has_widget_for(&h.screen, &Action::Continue));
    assert!(has_widget_for(&h.screen, &Action::Extend(3)));
    for &child in h.screen.tree.children(h.screen.status_trailing) {
        let [x, _, cw, _] = rect(&h.screen.tree, child);
        assert!(x >= 0.0 && x + cw <= size.width + 0.5, "{x}+{cw}");
    }
    let leading = h.screen.tree.parent(h.screen.status.badge).unwrap();
    let [lx, _, lw, _] = rect(&h.screen.tree, leading);
    let [tx, _, _, _] = rect(&h.screen.tree, h.screen.status_trailing);
    assert!(
        lx + lw <= tx + 0.5,
        "leading {lx}+{lw} runs into trailing at {tx}"
    );
}

#[test]
fn the_tools_open_from_the_keyboard_and_keep_the_draft_and_focus_on_refresh() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = crate::demo::session();
    h.deliver(Some(session.clone()));
    assert!(h.screen.tree.is_hidden(h.screen.tools_host));
    h.set_text(h.screen.composer.area, "予算も考慮してください");
    let toggle = widget_for(&h.screen, &Action::ToggleTools);
    h.screen.tree.set_focus(Some(toggle));
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Space);
    assert!(h.screen.tools_open);
    assert!(!h.screen.tree.is_hidden(h.screen.tools_host));
    assert_eq!(
        h.screen.tree.focused(),
        Some(widget_for(&h.screen, &Action::ToggleTools))
    );
    session.rev += 1;
    h.deliver(Some(session));
    assert!(h.screen.tools_open);
    assert_eq!(
        composer::text(&h.screen.tree, &h.screen.composer),
        "予算も考慮してください"
    );
    assert_eq!(
        h.screen.tree.focused(),
        Some(widget_for(&h.screen, &Action::ToggleTools))
    );
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Space);
    assert!(!h.screen.tools_open);
    assert!(h.screen.tree.is_hidden(h.screen.tools_host));
    assert!(h.drain().is_empty());
    open_tools(&mut h.screen, &mut h.text);
    h.deliver(None);
    assert!(!h.screen.tools_open);
    assert!(h.screen.tree.is_hidden(h.screen.tools_host));
}

/// The look the destructive button has when built for `theme`.
fn destructive_look(theme: &noa_gpui_core::Theme) -> noa_gpui_core::styling::StylePatch {
    let mut tree = UiTree::new();
    tree.set_theme(theme.clone());
    let root = tree.insert(None, Container::row());
    let id = tree.insert(Some(root), crate::chrome::destructive::button("x"));
    crate::chrome::destructive::set_armed(&mut tree, id, false);
    tree.computed_style(id).unwrap().clone()
}

#[test]
fn a_system_appearance_change_redraws_fixed_colours_and_keeps_the_view() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = crate::demo::held();
    h.deliver(Some(session.clone()));
    h.set_text(h.screen.composer.area, "下書きの介入");
    let issue = i("B");
    let filter = widget_for(&h.screen, &Action::Filter(issue.clone()));
    click(&mut h.screen, &mut h.text, filter);
    session.closed = true;
    session.rev += 1;
    h.deliver(Some(session));
    open_tools(&mut h.screen, &mut h.text);
    let close = widget_for(&h.screen, &Action::ClosePanes);
    h.screen.tree.set_focus(Some(close));
    let dark = h.screen.tree.theme().clone();
    assert_eq!(dark.appearance, noa_gpui_core::Appearance::Dark);
    let speaker = |screen: &Discussion| {
        subtree_of(&screen.tree, screen.center_host)
            .into_iter()
            .find(|&id| {
                screen
                    .tree
                    .get::<Label>(id)
                    .is_some_and(|l| l.text() == "claude")
            })
            .expect("a speaker's name in the chat")
    };
    let name = speaker(&h.screen);

    h.screen
        .set_system_appearance(noa_gpui_core::Appearance::Light);
    h.screen.prepare(window(), &mut h.text);
    let light = h.screen.tree.theme().clone();
    assert_eq!(light.appearance, noa_gpui_core::Appearance::Light);
    let close = widget_for(&h.screen, &Action::ClosePanes);
    let shown = h.screen.tree.computed_style(close).unwrap();
    let want = destructive_look(&light);
    assert_ne!(want.color, destructive_look(&dark).color);
    assert_eq!(shown.color, want.color);
    assert_eq!(shown.border_color, want.border_color);
    assert_ne!(speaker(&h.screen), name, "the speaker inks are built again");
    // Nothing the person set up goes.
    assert_eq!(h.screen.filter, Some(issue));
    assert!(h.screen.tools_open);
    assert_eq!(h.screen.tree.focused(), Some(close));
    assert_eq!(
        composer::text(&h.screen.tree, &h.screen.composer),
        "下書きの介入"
    );
    assert!(h.drain().is_empty());
}

#[test]
fn focus_on_repeated_issue_links_stays_in_its_pane_and_position() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = crate::demo::session();
    let action_item = session.minutes.section(MinuteSection::Actions)[0].clone();
    session
        .minutes
        .section_mut(MinuteSection::Actions)
        .push(action_item);
    h.deliver(Some(session.clone()));
    let links = |screen: &Discussion, host| {
        let pane = subtree_of(&screen.tree, host);
        screen
            .actions
            .iter()
            .filter(|(id, action)| *action == Action::Filter(i("B")) && pane.contains(id))
            .map(|(id, _)| *id)
            .collect::<Vec<_>>()
    };
    for host in [h.screen.center_host, h.screen.minutes_host] {
        let before = links(&h.screen, host);
        assert!(before.len() >= 2);
        h.screen.tree.set_focus(Some(before[1]));
        let mut message = session
            .messages
            .iter()
            .find(|message| message.issues.contains(&i("B")))
            .unwrap()
            .clone();
        message.id = session.next_message_id(0);
        session.messages.push(message);
        session.rev += 1;
        h.deliver(Some(session.clone()));
        let after = links(&h.screen, host);
        assert_eq!(h.screen.tree.focused(), Some(after[1]));
    }
}

#[test]
fn a_blocked_timeline_post_explains_why_from_the_footer() {
    use crate::live::timeline::{NOT_REGISTERED, Status};
    use noa_ipc::timeline_outbox::PublishState;

    let (mut screen, mut text) = laid_out();
    screen.timeline_state = Some(Status::Publish(PublishState::Pending));
    screen.rebuild(&mut text);
    assert!(!has_widget_for(&screen, &Action::ShowTimelineDetails));
    let notice = screen
        .tree
        .get::<Label>(screen.status.notice)
        .unwrap()
        .text();
    assert!(
        notice
            .split(" · ")
            .any(|part| part == "タイムライン: 投稿待ち"),
        "{notice}"
    );

    screen.timeline_state = Some(Status::Waiting {
        why: NOT_REGISTERED.into(),
    });
    screen.rebuild(&mut text);
    assert!(screen.tree.is_hidden(screen.tools_host));
    assert!(status_badges(&screen).contains(&"タイムライン: 要確認".to_owned()));
    let reason = widget_for(&screen, &Action::ShowTimelineDetails);
    assert_eq!(screen.tree.parent(reason), Some(screen.status_trailing));
    assert_eq!(
        noa_gpui_core::Widget::tooltip(
            screen.tree.get::<Button>(reason).unwrap(),
            Point::new(0.0, 0.0),
        ),
        Some(NOT_REGISTERED.to_owned())
    );
    screen.tree.set_focus(Some(reason));
    for _ in 0..2 {
        screen.dispatch(
            Event::KeyDown {
                key: noa_gpui_core::Key::Space,
                modifiers: Default::default(),
            },
            &mut text,
        );
        assert!(screen.tools_open);
        assert!(!screen.tree.is_hidden(screen.tools_host));
        assert!(labels_under(&screen.tree, screen.tools_host).contains(&NOT_REGISTERED.to_owned()));
        assert_eq!(
            screen.tree.focused(),
            Some(widget_for(&screen, &Action::ShowTimelineDetails))
        );
    }
}

#[test]
fn the_expanded_tools_fit_the_smallest_window() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = limited(crate::demo::held(), 9);
    session.workdir = Some(std::path::PathBuf::from("/repo"));
    h.deliver(Some(session));
    open_tools(&mut h.screen, &mut h.text);
    let size = Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32);
    h.screen.prepare(size, &mut h.text);
    let tools = subtree_of(&h.screen.tree, h.screen.tools_host);
    for (id, action) in &h.screen.actions {
        if tools.contains(id) {
            let [x, y, w, h_] = rect(&h.screen.tree, *id);
            assert!(
                x >= 0.0 && y >= 0.0 && x + w <= size.width + 0.5 && y + h_ <= size.height,
                "{action:?} is outside the window: {x}, {y}, {w}, {h_}"
            );
        }
    }
}

#[test]
fn the_view_switch_keeps_focus_and_choice_across_live_updates() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = crate::demo::session();
    h.deliver(Some(session.clone()));
    choose_view(&mut h.screen, &mut h.text, 1);
    assert_eq!(h.screen.center, Center::Map);
    session.rev += 1;
    h.deliver(Some(session));
    assert_eq!(selected_view(&h.screen), 1);
    assert_eq!(h.screen.tree.focused(), h.screen.center_tabs);
}

#[test]
fn return_uses_the_next_step_while_tabs_only_indicate_the_selected_view() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = crate::demo::held();
    h.deliver(Some(session.clone()));
    assert_eq!(selected_view(&h.screen), 0);
    h.screen.tree.set_focus(None);
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Enter);
    assert_eq!(h.drain(), vec![Command::Continue]);

    session.hold = false;
    session.rev += 1;
    h.deliver(Some(session));
    h.screen.run(Action::ShowMap, &mut h.text);
    assert_eq!(selected_view(&h.screen), 1);
    h.set_text(h.screen.composer.area, "運用コストも見てください");
    h.screen.tree.set_focus(None);
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Enter);
    assert!(matches!(
        h.drain().as_slice(),
        [Command::Intervene { body, .. }] if body == "運用コストも見てください"
    ));
}

#[test]
fn an_ended_discussion_hides_the_composer_and_restores_its_draft_when_extended() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = limited(crate::demo::held(), 4);
    h.deliver(Some(session.clone()));
    h.set_text(h.screen.composer.area, "復元手順も確認してください");
    let [x, y, w, height] = rect(&h.screen.tree, h.screen.composer.send);
    let old_send = Point::new(x + w / 2.0, y + height / 2.0);
    h.screen.tree.set_focus(Some(h.screen.composer.area));
    session.closed = true;
    session.rev += 1;
    h.deliver(Some(session.clone()));
    assert!(h.screen.tree.is_hidden(h.screen.composer.root));
    assert!(!has_widget_for(&h.screen, &Action::Send));
    assert!(h.screen.tree.focused().is_none());
    for event in [
        Event::PointerMove { pos: old_send },
        Event::PointerDown {
            pos: old_send,
            button: PointerButton::Primary,
        },
        Event::PointerUp {
            pos: old_send,
            button: PointerButton::Primary,
        },
    ] {
        h.screen.dispatch(event, &mut h.text);
    }
    // An action queued before the closing snapshot must not send either.
    h.screen.run(Action::Send, &mut h.text);
    assert!(
        !h.drain()
            .iter()
            .any(|command| matches!(command, Command::Intervene { .. }))
    );
    h.screen.prepare(window(), &mut h.text);

    open_tools(&mut h.screen, &mut h.text);
    let more = widget_for(&h.screen, &Action::Extend(1));
    click(&mut h.screen, &mut h.text, more);
    assert_eq!(h.drain(), vec![Command::Extend { by: 1 }]);
    session.closed = false;
    session.max_rounds = Some(5);
    session.rev += 1;
    h.deliver(Some(session.clone()));
    assert!(!h.screen.tree.is_hidden(h.screen.composer.root));
    assert_eq!(
        composer::text(&h.screen.tree, &h.screen.composer),
        "復元手順も確認してください"
    );
    let send = widget_for(&h.screen, &Action::Send);
    click(&mut h.screen, &mut h.text, send);
    assert!(matches!(
        h.drain().as_slice(),
        [Command::Intervene { body, .. }] if body == "復元手順も確認してください"
    ));

    session.closed = true;
    session.rev += 1;
    h.deliver(Some(session));
    h.screen.tree.set_focus(None);
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Enter);
    assert_eq!(h.drain(), vec![Command::NewDiscussion]);
}

// ── Review fixes ────────────────────────────────────────────────────────────

#[test]
fn each_agents_name_focuses_that_agents_pane() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    // Every author link names the participant it focuses.
    let mut named = 0;
    for (id, action) in &h.screen.actions {
        let Action::Focus(part) = action else {
            continue;
        };
        let labels = labels_under(&h.screen.tree, *id);
        if let [label] = &labels[..] {
            assert_eq!(*label, part_name(part), "{id:?}");
            named += 1;
        }
    }
    assert!(named > 4, "{named}");
    // Clicking the names on the last cards sends their own authors.
    for (who, part) in [("claude", "claude"), ("Noa", MODERATOR_ID)] {
        let link = h
            .screen
            .actions
            .iter()
            .rev()
            .find(|(id, a)| {
                matches!(a, Action::Focus(_)) && labels_under(&h.screen.tree, *id) == [who]
            })
            .map(|(id, _)| *id)
            .unwrap();
        click(&mut h.screen, &mut h.text, link);
        assert_eq!(h.drain(), vec![Command::Focus { part: p(part) }], "{who}");
    }
}

#[test]
fn a_read_only_view_has_no_inert_controls() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver_with(
        Link::Stored(demo_dir("disc-demo-1")),
        Some(crate::demo::session()),
    );
    // Names and receipts are plain, not links to a pane nothing runs.
    assert!(
        !h.screen
            .actions
            .iter()
            .any(|(_, a)| matches!(a, Action::Focus(_)))
    );
    let names = labels_under(&h.screen.tree, h.screen.center_host);
    assert!(names.iter().any(|l| l == "claude"), "names still show");
    // Every pressable left does something.
    for id in subtree_of(&h.screen.tree, h.screen.center_host) {
        if h.screen.tree.get::<Pressable>(id).is_some() {
            assert!(
                h.screen.actions.iter().any(|(w, _)| *w == id),
                "a pressable without an action: {:?}",
                labels_under(&h.screen.tree, id)
            );
        }
    }
}

#[test]
fn a_resumed_discussion_after_a_read_only_view_sends_interventions() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let session = crate::demo::session();
    h.deliver_with(Link::Stored(demo_dir("disc-demo-3")), Some(session.clone()));
    // Resumed: the runner's live session.
    let mut live = session;
    live.rev += 1;
    h.deliver(Some(live));
    h.set_text(h.screen.composer.area, "コストも見てください");
    let send = h.screen.composer.send;
    assert!(!h.screen.tree.is_hidden(send));
    click(&mut h.screen, &mut h.text, send);
    assert_eq!(
        h.drain(),
        vec![Command::Intervene {
            to: vec![],
            body: "コストも見てください".into(),
        }]
    );
}

#[test]
fn another_discussion_does_not_get_the_last_ones_unsent_intervention() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    h.set_text(h.screen.composer.area, "A への下書き");
    let mut other = crate::demo::session();
    other.id = discussion::model::types::SessionId::new("disc-other");
    h.deliver(Some(other.clone()));
    assert_eq!(composer::text(&h.screen.tree, &h.screen.composer), "");
    // Via the start view too.
    h.set_text(h.screen.composer.area, "B への下書き");
    h.deliver(None);
    h.deliver(Some(crate::demo::session()));
    assert_eq!(composer::text(&h.screen.tree, &h.screen.composer), "");
}

#[test]
fn a_debate_with_a_seen_id_in_the_next_discussion_still_comes_up() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(with_proposal()));
    assert_eq!(
        h.screen.center,
        Center::Debate(DebateView::of(DebateId::new("d2")))
    );
    h.deliver(None);
    let mut next = with_proposal();
    next.id = discussion::model::types::SessionId::new("disc-next");
    h.deliver(Some(next));
    assert_eq!(
        h.screen.center,
        Center::Debate(DebateView::of(DebateId::new("d2")))
    );
}

#[test]
fn a_proposal_shown_read_only_offers_only_the_way_back() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver_with(Link::Stored(demo_dir("disc-demo-3")), Some(with_proposal()));
    h.screen
        .run(Action::ShowDebate(DebateId::new("d2")), &mut h.text);
    h.screen.prepare(window(), &mut h.text);
    assert!(!has_widget_for(&h.screen, &Action::CancelDebate));
    let back = widget_for(&h.screen, &Action::BackToChat);
    click(&mut h.screen, &mut h.text, back);
    assert!(h.drain().is_empty(), "nothing declined");
    assert_eq!(h.screen.center, Center::Chat);
}

#[test]
fn resume_names_the_discussion_the_view_shows() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(None);
    h.list(crate::demo::history());
    // A then B clicked before either is shown; only A could be read.
    h.screen
        .run(Action::Open(demo_dir("disc-demo-3")), &mut h.text);
    h.screen
        .run(Action::Open(demo_dir("disc-demo-1")), &mut h.text);
    h.drain();
    h.deliver_with(
        Link::Stored(demo_dir("disc-demo-3")),
        Some(crate::demo::session()),
    );
    assert!(has_widget_for(
        &h.screen,
        &Action::Resume(demo_dir("disc-demo-3"))
    ));
    assert!(!has_widget_for(
        &h.screen,
        &Action::Resume(demo_dir("disc-demo-1"))
    ));
}

#[test]
fn a_one_off_stored_render_offers_nothing_it_cannot_do() {
    let going = Discussion::of_stored(demo_dir("disc-demo-3"), crate::demo::session());
    let mut ran_out = crate::demo::held();
    ran_out.max_rounds = Some(4);
    ran_out.closed = true;
    let ended = Discussion::of_stored(demo_dir("disc-demo-1"), ran_out.clone());
    assert!(ran_out.extendable().is_ok());
    for screen in [&going, &ended] {
        assert!(!screen.actions.iter().any(|(_, a)| matches!(
            a,
            Action::Resume(_) | Action::Extend(_) | Action::NewDiscussion
        )));
    }
    assert_eq!(status_badges(&ended)[0], "閲覧専用");
}

// ── Link state ──────────────────────────────────────────────────────────────

fn status_badges(screen: &Discussion) -> Vec<String> {
    let tag = |id: WidgetId| screen.tree.get::<Tag>(id).map(|t| t.text().to_owned());
    tag(screen.status.badge)
        .into_iter()
        .chain(
            screen
                .tree
                .children(screen.header.tags)
                .iter()
                .filter_map(|id| tag(*id)),
        )
        .collect()
}

#[test]
fn the_status_bar_shows_the_link() {
    let (screen, _text) = laid_out();
    assert_eq!(status_badges(&screen)[0], "デモ");
    let down = Discussion::of_snapshot(Snapshot {
        link: Link::Down("refused".into()),
        session: Some(std::sync::Arc::new(crate::demo::session())),
    });
    assert_eq!(status_badges(&down)[0], "Noa 未接続");
    let live = Discussion::of_snapshot(Snapshot {
        link: Link::Live,
        session: Some(std::sync::Arc::new(crate::demo::session())),
    });
    assert_eq!(status_badges(&live)[0], "Noa 接続中");
}

#[test]
fn an_unchanged_snapshot_does_not_rebuild_the_panes() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    let before = h.screen.tree.children(h.screen.center_host).to_vec();
    h.deliver(Some(crate::demo::session()));
    assert_eq!(h.screen.tree.children(h.screen.center_host), before);
}

#[test]
fn notices_from_the_live_layer_are_toasted() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.feed.notices.send("送信失敗: pane gone".into()).unwrap();
    h.screen.prepare(window(), &mut h.text);
    assert_eq!(h.screen.toasts, ["送信失敗: pane gone"]);
}

#[test]
fn the_start_views_workdir_is_empty_home_relative_or_an_existing_directory() {
    use crate::ui::start::workdir;
    assert_eq!(workdir(""), Ok(None));
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    assert_eq!(workdir("~"), Ok(Some(home.clone())));
    let tmp = std::env::temp_dir();
    assert_eq!(workdir(tmp.to_str().unwrap()), Ok(Some(tmp.clone())));
    assert!(workdir("relative/dir").unwrap_err().contains("絶対パス"));
    assert!(
        workdir("/no/such/dir/for/noa")
            .unwrap_err()
            .contains("ディレクトリではありません")
    );
}

#[test]
fn the_round_limit_is_sent_with_the_start() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(None);
    h.set_text(h.screen.start.topic, "t");
    let rounds = h.screen.start.max_rounds;
    h.screen
        .tree
        .update::<noa_gpui_core::widgets::NumberInput, _>(rounds, |n, cx| n.set_value(cx, 3.0));
    let start = h.screen.start.start_button;
    click(&mut h.screen, &mut h.text, start);
    let sent = h.drain();
    assert!(
        matches!(
            &sent[..],
            [Command::Start {
                max_rounds: Some(3),
                ..
            }]
        ),
        "{sent:?}"
    );
}

#[test]
fn ending_the_discussion_is_available_in_the_tools_until_it_has_ended() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = crate::demo::session();
    h.deliver(Some(session.clone()));
    open_tools(&mut h.screen, &mut h.text);
    let end = widget_for(&h.screen, &Action::Close);
    click(&mut h.screen, &mut h.text, end);
    assert_eq!(h.drain(), vec![Command::Close]);
    session.closed = true;
    session.rev += 1;
    h.deliver(Some(session));
    assert!(!has_widget_for(&h.screen, &Action::Close));
}

#[test]
fn the_panes_close_together_once_the_discussion_has_ended() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = crate::demo::session();
    h.deliver(Some(session.clone()));
    assert!(!has_widget_for(&h.screen, &Action::ClosePanes));
    session.closed = true;
    session.rev += 1;
    h.deliver(Some(session.clone()));
    open_tools(&mut h.screen, &mut h.text);
    let close = widget_for(&h.screen, &Action::ClosePanes);
    let button = h.screen.tree.get::<Button>(close).unwrap();
    assert_eq!(button.label(), CLOSE_PANES_LABEL);
    assert!(
        noa_gpui_core::Widget::key_equivalent(button).is_none(),
        "never on Return"
    );
    // Irreversible: a press only asks, in a Critical dialog.
    click(&mut h.screen, &mut h.text, close);
    assert_eq!(h.drain(), vec![]);
    let (alert, _) = h.screen.close_panes_alert.clone().expect("asked first");
    let asked = h.screen.tree.get::<Alert>(alert).unwrap();
    assert_eq!(asked.buttons()[0], "キャンセル");
    assert_eq!(asked.buttons()[1], CLOSE_PANES_CONFIRM);
    // A double click is no confirmation: the second press meets the dialog.
    click(&mut h.screen, &mut h.text, close);
    assert_eq!(h.drain(), vec![]);
    // Escape keeps the panes and gives the focus back to the button.
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Escape);
    assert!(h.screen.close_panes_alert.is_none());
    assert_eq!(h.drain(), vec![]);
    settle(&mut h.screen, &mut h.text);
    assert_eq!(h.screen.tree.overlays().count(), 0);
    let close = widget_for(&h.screen, &Action::ClosePanes);
    assert_eq!(h.screen.tree.focused(), Some(close));
    // Only the button named for the consequence closes them.
    click(&mut h.screen, &mut h.text, close);
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Tab);
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Space);
    assert_eq!(h.drain(), vec![Command::ClosePanes]);
    assert!(h.screen.close_panes_alert.is_none());
    assert_eq!(
        h.screen.tree.focused(),
        Some(widget_for(&h.screen, &Action::ClosePanes))
    );
    // A stored discussion has no runner and no panes of its own.
    h.deliver_with(Link::Stored(demo_dir("disc-demo-1")), Some(session));
    assert!(!has_widget_for(&h.screen, &Action::ClosePanes));
}

/// An ended discussion that was held after its rounds, with a draft left in
/// the composer and the dialog asking to close its panes up.
fn asking_to_close_panes() -> Harness {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = crate::demo::held();
    assert!(session.hold, "paused after each round");
    session.closed = true;
    h.deliver(Some(session));
    h.set_text(h.screen.composer.area, "下書きの介入");
    open_tools(&mut h.screen, &mut h.text);
    let close = widget_for(&h.screen, &Action::ClosePanes);
    click(&mut h.screen, &mut h.text, close);
    assert!(h.screen.close_panes_alert.is_some());
    h
}

#[test]
fn return_sends_nothing_at_all_while_closing_the_panes_is_asked() {
    let mut h = asking_to_close_panes();
    // Return is bound in the window (the next discussion) and the draft is
    // there to send: while the dialog shows, Return answers it with Cancel.
    assert!(has_widget_for(&h.screen, &Action::NewDiscussion));
    let (alert, _) = h.screen.close_panes_alert.clone().unwrap();
    assert_eq!(
        h.screen.tree.get::<Alert>(alert).unwrap().focused_control(),
        0,
        "the focus starts on Cancel"
    );
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Enter);
    assert_eq!(h.drain(), vec![]);
    assert!(h.screen.close_panes_alert.is_none());
    assert_eq!(
        composer::text(&h.screen.tree, &h.screen.composer),
        "下書きの介入"
    );
    settle(&mut h.screen, &mut h.text);
    // Space on the button focused first cancels too.
    let close = widget_for(&h.screen, &Action::ClosePanes);
    click(&mut h.screen, &mut h.text, close);
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Space);
    assert_eq!(h.drain(), vec![]);
    assert!(h.screen.close_panes_alert.is_none());
    settle(&mut h.screen, &mut h.text);
    // Without the dialog, the same Return does reach the window's default.
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Enter);
    assert_eq!(h.drain(), vec![Command::NewDiscussion]);
}

#[test]
fn the_question_about_the_panes_goes_when_the_discussion_does() {
    let mut h = asking_to_close_panes();
    let mut same = (*h.screen.session.clone().unwrap()).clone();
    same.rev += 1;
    h.deliver(Some(same.clone()));
    assert!(h.screen.close_panes_alert.is_some(), "an update keeps it");
    let mut other = same;
    other.id = discussion::model::types::SessionId::new("disc-other");
    h.deliver(Some(other));
    assert!(h.screen.close_panes_alert.is_none());
    assert_eq!(h.screen.tree.overlays().count(), 0);
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Tab);
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Space);
    assert!(!h.drain().contains(&Command::ClosePanes));
}

#[test]
fn every_status_control_of_an_ended_discussion_fits_the_smallest_window() {
    let (w, h_) = MIN_WINDOW;
    let size = Size::new(w as f32, h_ as f32);
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = limited(crate::demo::held(), 4);
    session.workdir = Some(std::path::PathBuf::from("/repo"));
    session.closed = true;
    h.deliver(Some(session));
    h.screen.prepare(size, &mut h.text);
    assert!(has_widget_for(&h.screen, &Action::ClosePanes));
    assert!(has_widget_for(&h.screen, &Action::Extend(3)));
    for &child in h.screen.tree.children(h.screen.status_trailing) {
        let [x, _, cw, _] = rect(&h.screen.tree, child);
        assert!(x >= 0.0 && x + cw <= size.width + 0.5, "{x}+{cw}");
    }
}

// ── Results ─────────────────────────────────────────────────────────────────

#[test]
fn copying_the_result_puts_its_markdown_on_the_clipboard() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let session = crate::demo::session();
    h.deliver(Some(session.clone()));
    open_tools(&mut h.screen, &mut h.text);
    let copy = widget_for(&h.screen, &Action::CopyResult);
    click(&mut h.screen, &mut h.text, copy);
    assert_eq!(
        h.screen.tree.clipboard().read_text(),
        Some(discussion::model::export::result_markdown(&session))
    );
    assert!(h.screen.toasts.iter().any(|t| t.contains("コピー")));
}

#[test]
fn exporting_the_minutes_asks_where_and_writes_the_file() {
    use noa_gpui_platform::FileDialogResult;
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let session = crate::demo::session();
    h.deliver(Some(session.clone()));
    open_tools(&mut h.screen, &mut h.text);
    let export = widget_for(&h.screen, &Action::ExportMinutes);
    click(&mut h.screen, &mut h.text, export);
    let dialogs = h.screen.take_file_dialogs();
    assert_eq!(dialogs.len(), 1);
    assert!(dialogs[0].save);
    assert!(
        dialogs[0].file_name.ends_with("-minutes.md"),
        "{}",
        dialogs[0].file_name
    );
    let path =
        std::env::temp_dir().join(format!("noa-discussion-minutes-{}.md", std::process::id()));
    h.screen
        .file_dialog_finished(FileDialogResult::Saved(path.clone()), &mut h.text);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        discussion::model::export::minutes_markdown(&session)
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn an_implementation_pane_is_offered_only_with_a_working_directory() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = crate::demo::session();
    h.deliver(Some(session.clone()));
    assert!(!has_widget_for(
        &h.screen,
        &Action::Implement(AgentKind::Claude)
    ));
    session.workdir = Some(std::path::PathBuf::from("/repo"));
    session.rev += 1;
    h.deliver(Some(session));
    for kind in AgentKind::ALL {
        assert!(has_widget_for(&h.screen, &Action::Implement(kind)));
    }
    open_tools(&mut h.screen, &mut h.text);
    let codex = widget_for(&h.screen, &Action::Implement(AgentKind::Codex));
    click(&mut h.screen, &mut h.text, codex);
    assert_eq!(
        h.drain(),
        vec![Command::Implement {
            agent: AgentKind::Codex
        }]
    );
}

#[test]
fn an_ended_discussion_offers_no_retry_and_no_debate_controls() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    // A failed brief and a proposed debate, then the user ends it.
    let mut session = with_proposal();
    let round = session.rounds.last_mut().unwrap();
    round.briefs[2].receipt.failed = Some("pane gone".into());
    session.closed = true;
    h.deliver(Some(session));
    assert!(!has_widget_for(&h.screen, &Action::Retry));
    assert!(!has_widget_for(
        &h.screen,
        &Action::ShowDebate(DebateId::new("d2"))
    ));
    assert_eq!(
        h.screen.center,
        Center::Chat,
        "the proposal does not come up"
    );
    // Opened anyway, the proposed debate is read-only.
    h.screen
        .run(Action::ShowDebate(DebateId::new("d2")), &mut h.text);
    assert!(!has_widget_for(&h.screen, &Action::ConfirmDebate));
    assert!(!has_widget_for(&h.screen, &Action::SwapSides));
}

// ── Map ─────────────────────────────────────────────────────────────────────

#[test]
fn the_map_tab_shows_every_issue_and_a_click_filters_the_chat() {
    let (mut screen, mut text) = laid_out();
    choose_view(&mut screen, &mut text, 1);
    assert_eq!(screen.center, Center::Map);
    // Every issue has a node on the map that opens it.
    let node_for = |s: &Discussion, issue: &IssueId| {
        s.actions
            .iter()
            .find(|(id, a)| s.map_nodes.contains(id) && *a == Action::Filter(issue.clone()))
            .map(|(id, _)| *id)
    };
    let issues: Vec<IssueId> = screen
        .session
        .as_ref()
        .unwrap()
        .issues
        .issues
        .iter()
        .map(|i| i.id.clone())
        .collect();
    assert!(!issues.is_empty());
    for issue in &issues {
        assert!(node_for(&screen, issue).is_some(), "no node for {issue}");
    }
    // A map node opens the chat filtered to its issue.
    let node = node_for(&screen, &i("C")).unwrap();
    click(&mut screen, &mut text, node);
    assert_eq!(screen.center, Center::Chat);
    assert_eq!(screen.filter, Some(i("C")));
}

#[test]
fn the_map_lays_its_nodes_out_without_overlap() {
    let (mut screen, mut text) = laid_out();
    screen.run(Action::ShowMap, &mut text);
    screen.prepare(window(), &mut text);
    let nodes: Vec<[f32; 4]> = screen
        .map_nodes
        .iter()
        .map(|id| rect(&screen.tree, *id))
        .collect();
    let session = screen.session.as_ref().unwrap();
    assert_eq!(
        nodes.len(),
        discussion::model::map::layout(session).nodes.len()
    );
    for (n, a) in nodes.iter().enumerate() {
        for b in &nodes[n + 1..] {
            let apart = a[0] + a[2] <= b[0] + 0.5
                || b[0] + b[2] <= a[0] + 0.5
                || a[1] + a[3] <= b[1] + 0.5
                || b[1] + b[3] <= a[1] + 0.5;
            assert!(apart, "{a:?} overlaps {b:?}");
        }
    }
    choose_view(&mut screen, &mut text, 0);
    assert_eq!(screen.center, Center::Chat);
}

#[test]
fn the_map_scrolls_both_ways() {
    let (mut screen, mut text) = laid_out();
    screen.run(Action::ShowMap, &mut text);
    // A small window: the demo's map is wider and taller than the pane.
    let small = Size::new(1122.0, 600.0);
    screen.prepare(small, &mut text);
    let topic = screen.map_nodes[0];
    let before = rect(&screen.tree, topic);
    let pos = Point::new(before[0] + 10.0, before[1] + 10.0);
    screen.dispatch(
        Event::Wheel {
            pos,
            delta: Point::new(-120.0, -80.0),
            glide: false,
        },
        &mut text,
    );
    screen.prepare(small, &mut text);
    let after = rect(&screen.tree, topic);
    assert!(
        after[0] < before[0] - 1.0,
        "no horizontal scroll: {before:?} -> {after:?}"
    );
    assert!(
        after[1] < before[1] - 1.0,
        "no vertical scroll: {before:?} -> {after:?}"
    );
}

#[test]
fn the_map_saves_as_a_png_of_the_whole_map() {
    use noa_gpui_platform::FileDialogResult;
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let session = crate::demo::session();
    h.deliver(Some(session.clone()));
    // Only on the map.
    assert!(!has_widget_for(&h.screen, &Action::ExportMap));
    h.screen.run(Action::ShowMap, &mut h.text);
    h.screen.prepare(window(), &mut h.text);
    let save = widget_for(&h.screen, &Action::ExportMap);
    click(&mut h.screen, &mut h.text, save);
    let dialogs = h.screen.take_file_dialogs();
    assert_eq!(dialogs.len(), 1);
    assert!(dialogs[0].save);
    assert!(
        dialogs[0].file_name.ends_with("-map.png"),
        "{}",
        dialogs[0].file_name
    );
    let path = std::env::temp_dir().join(format!("noa-discussion-map-{}.png", std::process::id()));
    h.screen
        .file_dialog_finished(FileDialogResult::Saved(path.clone()), &mut h.text);
    let png = std::fs::read(&path).unwrap();
    assert_eq!(&png[1..4], b"PNG");
    let width = u32::from_be_bytes(png[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(png[20..24].try_into().unwrap());
    let map = discussion::model::map::layout(&session);
    let (w, hgt) = (map.width.ceil() as u32, map.height.ceil() as u32);
    // At 2x: the whole map, not the part the pane shows.
    assert_eq!((width, height), (w * 2, hgt * 2));
    assert!(
        h.screen.toasts.iter().any(|t| t.contains("画像")),
        "{:?}",
        h.screen.toasts
    );
    let _ = std::fs::remove_file(&path);
}

/// The first scroll view under `host`, depth first.
fn scroll_under(tree: &UiTree, host: WidgetId) -> WidgetId {
    let mut stack = vec![host];
    while let Some(id) = stack.pop() {
        if tree.get::<ScrollView>(id).is_some() {
            return id;
        }
        stack.extend(tree.children(id).iter().rev().copied());
    }
    panic!("no scroll view under {host:?}");
}

fn scroll_position(tree: &UiTree, id: WidgetId) -> Point {
    tree.get::<ScrollView>(id).unwrap().scroll_position()
}

/// Scrolls the first scroll view under `host` by `delta`, then delivers the
/// same session one revision later, as a receipt update does. Returns the
/// position before and after the update.
fn scrolled_across_an_update(
    h: &mut Harness,
    host: WidgetId,
    delta: Point,
    size: Size,
) -> (Point, Point) {
    h.screen.prepare(size, &mut h.text);
    let scroll = scroll_under(&h.screen.tree, host);
    let [x, y, w, height] = rect(&h.screen.tree, scroll);
    h.screen.dispatch(
        Event::Wheel {
            pos: Point::new(x + w / 2.0, y + height / 2.0),
            delta,
            glide: false,
        },
        &mut h.text,
    );
    h.screen.prepare(size, &mut h.text);
    let before = scroll_position(&h.screen.tree, scroll);
    let mut session = (**h.screen.session.as_ref().unwrap()).clone();
    session.rev += 1;
    h.feed
        .snapshots
        .send(Snapshot {
            link: Link::Live,
            session: Some(std::sync::Arc::new(session)),
        })
        .unwrap();
    h.screen.prepare(size, &mut h.text);
    let after = scroll_position(&h.screen.tree, scroll_under(&h.screen.tree, host));
    (before, after)
}

#[test]
fn a_live_update_keeps_the_chat_where_the_user_scrolled_it() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    let host = h.screen.center_host;
    // Up from the end, where the chat opens.
    let (before, after) = scrolled_across_an_update(&mut h, host, Point::new(0.0, 300.0), window());
    let scroll = scroll_under(&h.screen.tree, host);
    assert!(
        !h.screen
            .tree
            .get::<ScrollView>(scroll)
            .unwrap()
            .is_following_end(),
        "the chat went back to its end"
    );
    assert!((after.y - before.y).abs() < 1.0, "{before:?} -> {after:?}");
}

#[test]
fn a_live_update_keeps_the_map_where_the_user_panned_it() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    h.screen.run(Action::ShowMap, &mut h.text);
    let size = Size::new(window().width, 720.0);
    h.screen.prepare(size, &mut h.text);
    let host = h.screen.center_host;
    let (before, after) = scrolled_across_an_update(&mut h, host, Point::new(-120.0, -80.0), size);
    assert!(
        before.x > 1.0 && before.y > 1.0,
        "the map did not scroll: {before:?}"
    );
    assert!(
        (after.x - before.x).abs() < 1.0 && (after.y - before.y).abs() < 1.0,
        "{before:?} -> {after:?}"
    );
}

#[test]
fn a_live_update_keeps_the_tree_and_the_minutes_where_they_were() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    // Taller than both panes.
    let mut session = crate::demo::session();
    for n in 0..12 {
        let mut issue = session.issues.issues[0].clone();
        issue.id = IssueId::new(format!("Z{n}"));
        issue.parent = None;
        session.issues.issues.push(issue);
        let item = session.minutes.section(MinuteSection::Decisions)[0].clone();
        session
            .minutes
            .section_mut(MinuteSection::Decisions)
            .push(item);
    }
    h.deliver(Some(session));
    // The smallest window shows one pane at a time: each is shown first.
    for (pane, host) in [
        (0, h.screen.tree_host),
        (layout::MINUTES_PANE, h.screen.minutes_host),
    ] {
        h.screen.run(Action::CompactPane(pane), &mut h.text);
        let (before, after) = scrolled_across_an_update(
            &mut h,
            host,
            Point::new(0.0, -200.0),
            Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32),
        );
        assert!(before.y > 1.0, "did not scroll: {before:?}");
        assert!((after.y - before.y).abs() < 1.0, "{before:?} -> {after:?}");
    }
}

#[test]
fn six_panel_rows_fit_the_card_and_scroll_into_a_short_window() {
    let small = Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32);
    for size in [window(), small] {
        let (channel, feed) = test_channel();
        let mut h = Harness::new(channel, feed);
        h.deliver(None);
        for _ in 0..MAX_PANEL - AgentKind::ALL.len() {
            h.screen.run(Action::AddPanelRow, &mut h.text);
        }
        h.screen.prepare(size, &mut h.text);
        let card = h.screen.tree.parent(h.screen.start.topic).unwrap();
        let [cx, cy, cw, _] = rect(&h.screen.tree, card);
        assert!(cy >= 0.0, "the card starts in view: {cy}");
        for row in &h.screen.start.panel {
            let [x, _, w, _] = rect(&h.screen.tree, row.remove);
            assert!(x + w <= cx + cw, "{size:?}: a row overflows its card");
        }
        let scroll = scroll_under(&h.screen.tree, h.screen.start.root);
        let [x, y, w, height] = rect(&h.screen.tree, scroll);
        h.screen.dispatch(
            Event::Wheel {
                pos: Point::new(x + w / 2.0, y + height / 2.0),
                delta: Point::new(0.0, -2000.0),
                glide: false,
            },
            &mut h.text,
        );
        h.screen.prepare(size, &mut h.text);
        let [_, by, _, bh] = rect(&h.screen.tree, h.screen.start.start_button);
        assert!(
            by + bh <= y + height,
            "{size:?}: the start button is out of view"
        );
    }
}

mod auto_assign {
    use super::*;
    use discussion::auto_assign::{
        Assignment, Cancel, Job, Pick, PlanError, Planning, RawPick, validate,
    };
    use noa_gpui_core::Key;
    use noa_gpui_core::widgets::{Menu, MenuItem, PullDownButton};
    use std::sync::{atomic::Ordering, mpsc};

    struct FakeJob {
        job: Job,
        result: mpsc::Sender<Result<Assignment, PlanError>>,
        cancel: Cancel,
    }

    impl Harness {
        fn fake_planner(&mut self) -> mpsc::Receiver<FakeJob> {
            let (tx, jobs) = mpsc::channel();
            self.screen.auto.spawn = Box::new(move |job, _wake| {
                let (result, rx) = mpsc::channel();
                let cancel = Cancel::default();
                tx.send(FakeJob {
                    job,
                    result,
                    cancel: cancel.clone(),
                })
                .unwrap();
                Planning { rx, cancel }
            });
            jobs
        }

        fn type_into(&mut self, id: WidgetId, value: &str) {
            self.screen.tree.set_focus(Some(id));
            self.screen
                .dispatch(Event::Text(value.into()), &mut self.text);
        }

        fn key(&mut self, key: Key) {
            self.screen.dispatch(
                Event::KeyDown {
                    key,
                    modifiers: Default::default(),
                },
                &mut self.text,
            );
        }

        /// The shown control of the auto-assign header of type `W`.
        fn auto_shown<W: noa_gpui_core::Widget>(&self) -> WidgetId {
            let tree = &self.screen.tree;
            *tree
                .children(self.screen.start.auto_controls)
                .iter()
                .find(|&&id| tree.get::<W>(id).is_some() && !tree.is_hidden(id))
                .expect("the control is shown")
        }

        fn auto_menu(&self) -> WidgetId {
            self.auto_shown::<PullDownButton>()
        }

        fn auto_cancel(&self) -> WidgetId {
            self.auto_shown::<Button>()
        }

        /// Opens the pull-down and moves to its `index`th planner.
        fn highlight_planner(&mut self, index: usize) {
            self.open_planners();
            for _ in 0..=index {
                self.key(Key::ArrowDown);
            }
        }

        fn choose(&mut self, index: usize) {
            self.highlight_planner(index);
            self.key(Key::Enter);
        }

        fn open_planners(&mut self) -> Vec<String> {
            let menu = self.auto_menu();
            self.screen.tree.set_focus(Some(menu));
            self.key(Key::Space);
            self.screen
                .tree
                .overlays()
                .find_map(|id| self.screen.tree.get::<Menu>(id))
                .unwrap()
                .items()
                .iter()
                .map(MenuItem::label)
                .map(str::to_owned)
                .collect()
        }

        fn poll(&mut self) {
            self.screen.prepare(window(), &mut self.text);
        }
    }

    fn form() -> Harness {
        let (channel, feed) = test_channel();
        let mut h = Harness::new(channel, feed);
        h.deliver(None);
        h.type_into(h.screen.start.topic, "データベースを比較");
        h
    }

    fn answer(fake: FakeJob) -> Assignment {
        let job = fake.job;
        let request = (job.request)();
        let raw = request
            .slots
            .iter()
            .enumerate()
            .map(|(i, slot)| {
                let kind = [AgentKind::Codex, AgentKind::Agy, AgentKind::Claude][i % 3];
                RawPick {
                    slot: slot.id.clone(),
                    agent: kind.command().into(),
                    model: Some(kind.models()[0].into()),
                    effort: Some("high".into()),
                    reason: format!("{} の評価を担当", slot.id),
                }
            })
            .collect();
        let result = validate(raw, &request, &job.planner, &job.check).unwrap();
        fake.result.send(Ok(result.clone())).unwrap();
        result
    }

    #[test]
    fn only_installed_planners_are_offered_and_the_form_must_be_readable() {
        let (channel, feed) = test_channel();
        let mut h = Harness::pending(channel, feed);
        h.deliver(None);
        assert!(!h.screen.tree.is_enabled(h.auto_menu()));
        h.installed(Installed::Found(vec![AgentKind::Codex, AgentKind::Agy]));
        assert!(!h.screen.tree.is_enabled(h.auto_menu()));
        assert!(note_of(&h).iter().any(|s| s == "議題を入力してください"));
        h.type_into(h.screen.start.topic, "議題");
        assert_eq!(h.open_planners(), ["codex で決める"]);
        h.key(Key::Escape);
        h.type_into(h.screen.start.workdir, "relative");
        assert!(!h.screen.tree.is_enabled(h.auto_menu()));
        assert!(
            note_of(&h)
                .iter()
                .any(|s| s.contains("絶対パスではありません"))
        );
        h.installed(Installed::Found(vec![AgentKind::Agy]));
        assert!(!h.screen.tree.is_enabled(h.auto_menu()));
        assert!(note_of(&h).contains(&PlanError::NoPlanner.message("")));
    }

    #[test]
    fn planner_receives_topic_directory_roles_candidates_and_setup_check() {
        let mut h = form();
        let workdir = std::env::temp_dir();
        let workdir_text = workdir.to_str().unwrap();
        h.type_into(h.screen.start.workdir, workdir_text);
        let jobs = h.fake_planner();
        assert_eq!(h.open_planners(), ["claude で決める", "codex で決める"]);
        h.key(Key::ArrowDown);
        h.key(Key::ArrowDown);
        h.key(Key::Enter);
        let job = jobs.try_recv().unwrap().job;
        assert_eq!(job.planner.agent, "codex");
        assert_eq!(job.cwd, workdir);
        let req = (job.request)();
        assert!(req.content.contains("データベースを比較") && req.content.contains(workdir_text));
        assert_eq!(
            req.slots.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["moderator", "panelist-1", "panelist-2", "panelist-3"]
        );
        assert_eq!(
            req.slots[0].role,
            "moderator: steers the discussion and writes the minutes"
        );
        assert!(req.slots[1..].iter().all(|s| s.role == "panelist"));
        for (candidate, kind) in req.candidates.iter().zip(AgentKind::ALL) {
            assert_eq!(candidate.agent, kind.command());
            assert_eq!(candidate.models, kind.models());
            assert_eq!(candidate.efforts, kind.efforts());
        }
        assert_eq!(req.candidates.len(), 3);
        let unsafe_model = Pick {
            slot: "moderator".into(),
            agent: "codex".into(),
            model: Some("-bad".into()),
            effort: None,
            reason: "理由".into(),
        };
        assert!(
            job.check.as_ref()(&unsafe_model)
                .unwrap_err()
                .contains("モデル名")
        );
    }

    #[test]
    fn fill_shows_every_reason_then_start_records_only_confirmed_choices() {
        let mut h = form();
        let jobs = h.fake_planner();
        h.choose(0);
        assert!(h.screen.tree.is_enabled(h.screen.start.start_button));
        assert!(
            labels_under(&h.screen.tree, h.screen.start.auto_controls)
                .iter()
                .any(|s| s.contains("claude が割り当てを決めています"))
        );
        let assignment = answer(jobs.try_recv().unwrap());
        h.poll();
        let form = start::read(&h.screen.tree, &h.screen.start);
        assert_eq!(form.topic, "データベースを比較");
        assert_eq!(form.max_rounds, 5);
        assert_eq!(form.panel.len(), 3);
        let lines = note_of(&h);
        assert!(
            lines[0].contains("claude (sonnet · medium) が決定")
                && lines[0].contains("ディスカッションを開始")
        );
        for (i, (picked, choice)) in assignment
            .picks
            .iter()
            .zip(std::iter::once(&form.moderator).chain(&form.panel))
            .enumerate()
        {
            assert_eq!(choice.kind.command(), picked.agent);
            assert_eq!(choice.setup.model, picked.model);
            assert_eq!(choice.setup.effort, picked.effort);
            let slot = if i == 0 {
                "司会".into()
            } else {
                format!("パネリスト {i}")
            };
            assert_eq!(
                lines[i + 1],
                format!("{slot}: {} — {}", choice.label(), picked.reason)
            );
        }
        assert!(h.drain().is_empty());
        let model = h.screen.start.panel[0].setup.model;
        h.type_into(model, "2");
        assert!(note_of(&h)[2].ends_with("（手動で変更）"));
        h.screen.run(Action::Start, &mut h.text);
        let commands = h.drain();
        let [
            Command::Start {
                auto: Some(record),
                moderator,
                panel,
                ..
            },
        ] = commands.as_slice()
        else {
            panic!("missing automatic start")
        };
        assert_eq!(*moderator, form.moderator);
        assert_ne!(panel[0], form.panel[0]);
        assert_eq!(record.overridden, ["panelist-1"]);
        assert_eq!(
            record.picks,
            [
                assignment.picks[0].clone(),
                assignment.picks[2].clone(),
                assignment.picks[3].clone()
            ]
        );
        assert_eq!(record.planner, assignment.planner);
        assert!(record.at > 0);
    }

    #[test]
    fn failure_names_cause_and_preserves_rows() {
        let mut h = form();
        let jobs = h.fake_planner();
        let before = start::read(&h.screen.tree, &h.screen.start);
        h.choose(0);
        jobs.try_recv()
            .unwrap()
            .result
            .send(Err(PlanError::Invalid("存在しない枠 judge".into())))
            .unwrap();
        h.poll();
        assert!(
            note_of(&h)[0]
                .contains("claude (sonnet · medium) の割り当てが不正です: 存在しない枠 judge")
        );
        let after = start::read(&h.screen.tree, &h.screen.start);
        assert_eq!(
            (after.moderator, after.panel),
            (before.moderator, before.panel)
        );
        assert!(h.drain().is_empty());
    }

    #[test]
    fn editing_adding_or_removing_a_row_refuses_the_whole_fill() {
        for change in 0..3 {
            let mut h = form();
            let jobs = h.fake_planner();
            h.choose(0);
            match change {
                0 => h.type_into(h.screen.start.moderator_setup.model, "custom"),
                1 => h.screen.run(Action::AddPanelRow, &mut h.text),
                _ => h.screen.run(Action::RemovePanelRow(0), &mut h.text),
            }
            let edited = start::read(&h.screen.tree, &h.screen.start);
            answer(jobs.try_recv().unwrap());
            h.poll();
            assert!(note_of(&h)[0].contains("選択が変わったため反映しませんでした"));
            let after = start::read(&h.screen.tree, &h.screen.start);
            assert_eq!(
                (after.moderator, after.panel),
                (edited.moderator, edited.panel)
            );
            assert!(h.drain().is_empty());
        }
    }

    #[test]
    fn a_removed_and_re_added_row_refuses_the_fill_though_the_values_match() {
        let mut h = form();
        // The last two rows share a kind on the default setup, so a row
        // added after removing the last holds the same values.
        let last = h.screen.start.panel.len() - 1;
        h.screen.run(Action::RemovePanelRow(last), &mut h.text);
        h.screen.run(Action::AddPanelRow, &mut h.text);
        let jobs = h.fake_planner();
        h.choose(0);
        let planned = start::read(&h.screen.tree, &h.screen.start);
        assert_eq!(planned.panel[last - 1], planned.panel[last]);
        h.screen.run(Action::RemovePanelRow(last), &mut h.text);
        h.screen.run(Action::AddPanelRow, &mut h.text);
        let edited = start::read(&h.screen.tree, &h.screen.start);
        // The new row holds the removed row's default kind and setup.
        assert_eq!(edited.panel, planned.panel);
        answer(jobs.try_recv().unwrap());
        h.poll();
        assert!(note_of(&h)[0].contains("選択が変わったため反映しませんでした"));
        let after = start::read(&h.screen.tree, &h.screen.start);
        assert_eq!(
            (after.moderator, after.panel),
            (edited.moderator, edited.panel)
        );
        assert!(h.drain().is_empty());
    }

    #[test]
    fn cancel_and_manual_start_discard_outstanding_results() {
        let mut h = form();
        let jobs = h.fake_planner();
        h.choose(0);
        let first = jobs.try_recv().unwrap();
        h.poll();
        let cancel = h.auto_cancel();
        click(&mut h.screen, &mut h.text, cancel);
        assert!(first.cancel.load(Ordering::Acquire));
        h.choose(0);
        assert!(first.result.send(Err(PlanError::Timeout(180))).is_err());
        let second = jobs.try_recv().unwrap();
        h.screen.run(Action::Start, &mut h.text);
        assert!(second.cancel.load(Ordering::Acquire));
        assert!(
            matches!(&h.drain()[..], [Command::Start { auto: None, moderator, .. }] if *moderator == AgentKind::Claude.into())
        );
        assert!(note_of(&h).is_empty());
    }

    #[test]
    fn a_replan_keeps_the_applied_fill_until_another_fill_replaces_it() {
        let mut h = form();
        let jobs = h.fake_planner();
        h.choose(0);
        let assignment = answer(jobs.try_recv().unwrap());
        h.poll();
        let applied = start::read(&h.screen.tree, &h.screen.start);
        let block = note_of(&h);
        assert_eq!(block.len(), 1 + assignment.picks.len());

        // Running, cancelled, failed, refused: the rows still hold the
        // first fill, and so do the block and the record.
        h.choose(1);
        assert_eq!(note_of(&h), block);
        h.poll(); // Lays out the 中止 button just shown.
        let cancel = h.auto_cancel();
        click(&mut h.screen, &mut h.text, cancel);
        assert!(jobs.try_recv().unwrap().cancel.load(Ordering::Acquire));
        assert_eq!(note_of(&h), block);

        h.choose(1);
        let failed = jobs.try_recv().unwrap();
        failed.result.send(Err(PlanError::Timeout(180))).unwrap();
        h.poll();
        let lines = note_of(&h);
        assert!(lines[0].starts_with("自動割り当てに失敗しました"));
        assert_eq!(lines[1..], block);

        h.choose(1);
        let refused = jobs.try_recv().unwrap();
        h.screen.run(Action::AddPanelRow, &mut h.text);
        answer(refused);
        h.poll();
        let lines = note_of(&h);
        assert!(lines[0].contains("選択が変わったため反映しませんでした"));
        assert_eq!(lines[1..], block);

        h.choose(1);
        let pending = jobs.try_recv().unwrap();
        h.screen.run(Action::Start, &mut h.text);
        assert!(pending.cancel.load(Ordering::Acquire));
        let [
            Command::Start {
                auto: Some(record),
                moderator,
                panel,
                ..
            },
        ] = &h.drain()[..]
        else {
            panic!("the applied fill is recorded")
        };
        assert_eq!(*moderator, applied.moderator);
        assert_eq!(panel[..applied.panel.len()], applied.panel);
        assert_eq!(record.planner, assignment.planner);
        assert_eq!(record.picks, assignment.picks);
        assert!(record.overridden.is_empty());
    }

    #[test]
    fn removing_a_filled_row_overrides_only_that_row() {
        let mut h = form();
        let jobs = h.fake_planner();
        h.choose(0);
        let assignment = answer(jobs.try_recv().unwrap());
        h.poll();
        let [moderator, removed, second, third] = assignment.picks.as_slice() else {
            panic!("expected three panelists")
        };
        h.screen.run(Action::RemovePanelRow(0), &mut h.text);
        let lines = note_of(&h);
        assert!(lines[1].ends_with(&moderator.reason));
        assert!(lines[2].ends_with(&format!("{}（手動で変更）", removed.reason)));
        assert!(lines[3].ends_with(&second.reason));
        assert!(lines[4].ends_with(&third.reason));
        h.screen.run(Action::Start, &mut h.text);
        let [
            Command::Start {
                auto: Some(record), ..
            },
        ] = &h.drain()[..]
        else {
            panic!("the unchanged rows are recorded")
        };
        assert_eq!(record.overridden, [removed.slot.as_str()]);
        assert_eq!(
            record.picks,
            [moderator.clone(), second.clone(), third.clone()]
        );
    }

    #[test]
    fn the_planner_menu_and_its_focus_survive_rebuilds() {
        let mut h = form();
        let jobs = h.fake_planner();
        let menu = h.auto_menu();
        h.highlight_planner(1);
        // A history or link update rebuilds the start view meanwhile.
        h.screen.rebuild(&mut h.text);
        h.key(Key::Enter);
        let codex = jobs.try_recv().expect("the open menu keeps its choice");
        assert_eq!(codex.job.planner.agent, "codex");
        let cancel = h.auto_cancel();
        assert_eq!(h.screen.tree.focused(), Some(cancel));
        h.screen.rebuild(&mut h.text);
        assert_eq!(h.screen.tree.focused(), Some(cancel));
        h.key(Key::Space);
        assert!(codex.cancel.load(Ordering::Acquire));
        assert_eq!((h.auto_menu(), h.screen.tree.focused()), (menu, Some(menu)));

        h.choose(0);
        assert_eq!(h.screen.tree.focused(), Some(h.auto_cancel()));
        answer(jobs.try_recv().unwrap());
        h.poll();
        assert_eq!(h.screen.tree.focused(), Some(menu));
    }
}

#[test]
fn prepare_settles_when_nothing_changes() {
    let session = crate::demo::session();
    let debate = Action::ShowDebate(session.debates[0].id.clone());
    let issue = session.issues.issues[0].id.clone();
    let stored = || Discussion::of_stored(demo_dir("disc-demo-1"), crate::demo::session());
    let states: [(&str, fn() -> Discussion); 3] = [
        ("demo", Discussion::demo),
        ("held", Discussion::demo_held),
        ("start", Discussion::demo_start),
    ];
    let views = [
        None,
        Some(Action::ShowChat),
        Some(Action::ShowMap),
        Some(debate),
        Some(Action::DraftDebate(issue.clone())),
        Some(Action::Filter(issue)),
        Some(Action::ToggleTools),
    ];
    let sizes = [window(), Size::new(720.0, 640.0)];
    let screens = states
        .iter()
        .map(|(name, make)| (*name, make as &dyn Fn() -> Discussion))
        .chain([("stored", &stored as &dyn Fn() -> Discussion)]);
    for (name, make) in screens {
        for view in &views {
            if name == "start" && view.is_some() {
                continue;
            }
            for size in sizes {
                let mut screen = make();
                let mut text = TextStore::new(Default::default());
                screen.prepare(size, &mut text);
                if let Some(action) = view {
                    screen.run(action.clone(), &mut text);
                }
                let mut changed = 0;
                while screen.prepare(size, &mut text) {
                    changed += 1;
                    assert!(changed < 5, "{name} {view:?} {size:?} never settles");
                }
                assert!(
                    !screen.tree.wants_animation_frame(),
                    "{name} {view:?} {size:?} keeps asking for frames"
                );
                assert!(!screen.prepare(size, &mut text));
            }
        }
    }
}

// ── Narrow window ───────────────────────────────────────────────────────────

fn narrow() -> Size {
    Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32)
}

fn shown(screen: &Discussion, id: WidgetId) -> bool {
    let mut at = Some(id);
    while let Some(id) = at {
        if screen.tree.is_hidden(id) {
            return false;
        }
        at = screen.tree.parent(id);
    }
    true
}

#[test]
fn the_smallest_window_is_the_documented_one_and_shows_one_pane_at_a_time() {
    let (w, h) = MIN_WINDOW;
    // The size the guide promises for this window (and every widget's).
    let guide = include_str!("../../../../docs/workflow-widgets-ui.md");
    let promised = format!("ディスカッションの最小ウィンドウは{w}×{h}");
    assert!(guide.contains(&promised), "{promised}");
    // It is narrower than the three panes: the narrow layout is what makes
    // it usable, with the state and the next step inside the window.
    let size = Size::new(w as f32, h as f32);
    assert!(size.width < layout::SPLIT_WIDTH);
    let mut screen = Discussion::demo_held();
    let mut text = TextStore::new(Default::default());
    screen.prepare(size, &mut text);
    assert!(screen.layout.compact);
    assert!(shown(&screen, screen.layout.bar));
    let next = widget_for(&screen, &Action::Continue);
    for id in [next, screen.status.notice, screen.header.tags] {
        let [x, y, cw, ch] = rect(&screen.tree, id);
        assert!(x >= 0.0 && x + cw <= size.width + 0.5, "{x}+{cw}");
        assert!(y >= 0.0 && y + ch <= size.height + 0.5, "{y}+{ch}");
    }
    assert!(status_shown_whole(&screen));
}

#[test]
fn a_narrow_window_switches_panes_and_keeps_the_draft() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    h.set_text(h.screen.composer.area, "下書きの介入");
    h.screen.prepare(narrow(), &mut h.text);
    assert!(h.screen.layout.compact);
    assert!(shown(&h.screen, h.screen.layout.bar));
    let panes = [
        h.screen.tree_host,
        h.screen.center_host,
        h.screen.minutes_host,
    ];
    let only = |screen: &Discussion, visible: usize| {
        for (index, pane) in panes.iter().enumerate() {
            assert_eq!(shown(screen, *pane), index == visible, "pane {index}");
        }
    };
    only(&h.screen, layout::CHAT_PANE);
    // The pane bar takes the chat / map choice: no second row of tabs.
    assert_eq!(h.screen.center_tabs, None);
    for (pane, action) in [
        (0, Action::CompactPane(0)),
        (layout::CHAT_PANE, Action::ShowMap),
        (
            layout::MINUTES_PANE,
            Action::CompactPane(layout::MINUTES_PANE),
        ),
        (layout::CHAT_PANE, Action::ShowChat),
    ] {
        h.screen.run(action, &mut h.text);
        h.screen.prepare(narrow(), &mut h.text);
        only(&h.screen, pane);
        for (_, id) in [(0, h.screen.tree_host), (1, h.screen.minutes_host)] {
            let [x, _, w, _] = rect(&h.screen.tree, id);
            if shown(&h.screen, id) {
                assert!(x >= 0.0 && x + w <= narrow().width + 0.5, "{x}+{w}");
            }
        }
        assert_eq!(
            composer::text(&h.screen.tree, &h.screen.composer),
            "下書きの介入"
        );
    }
    h.screen.prepare(window(), &mut h.text);
    assert!(!h.screen.layout.compact);
    assert!(!shown(&h.screen, h.screen.layout.bar));
    for pane in panes {
        assert!(shown(&h.screen, pane));
    }
    assert!(h.screen.center_tabs.is_some());
    assert_eq!(
        composer::text(&h.screen.tree, &h.screen.composer),
        "下書きの介入"
    );
}

#[test]
fn choosing_an_issue_in_a_narrow_window_shows_the_filtered_chat() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    h.screen.prepare(narrow(), &mut h.text);
    h.screen.run(Action::CompactPane(0), &mut h.text);
    h.screen.prepare(narrow(), &mut h.text);
    let issue = widget_for(&h.screen, &Action::Filter(i("C")));
    h.screen.tree.set_focus(Some(issue));
    h.screen.run(Action::Filter(i("C")), &mut h.text);
    h.screen.prepare(narrow(), &mut h.text);
    assert_eq!(h.screen.filter, Some(i("C")));
    assert!(shown(&h.screen, h.screen.center_host));
    assert!(!shown(&h.screen, h.screen.tree_host));
    // Focus left the hidden pane for the pane bar, not for nowhere.
    assert_eq!(h.screen.tree.focused(), Some(h.screen.layout.switch));
}

#[test]
fn a_proposed_debate_is_cued_from_another_pane_of_a_narrow_window() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(with_proposal()));
    h.screen.prepare(narrow(), &mut h.text);
    h.screen
        .run(Action::CompactPane(layout::MINUTES_PANE), &mut h.text);
    h.screen.prepare(narrow(), &mut h.text);
    let cue = widget_for(&h.screen, &Action::ShowDebate(DebateId::new("d2")));
    assert!(h.screen.within(cue, h.screen.layout.bar));
    assert!(shown(&h.screen, cue));
    click(&mut h.screen, &mut h.text, cue);
    h.screen.prepare(narrow(), &mut h.text);
    assert!(shown(&h.screen, h.screen.center_host));
    assert!(matches!(h.screen.center, Center::Debate(_)));
}

#[test]
fn return_never_approves_a_proposed_debate() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut session = crate::demo::held();
    session.debates.push(Debate {
        id: DebateId::new("d2"),
        issue: i("C"),
        pro: vec![p("agy")],
        con: vec![p("codex")],
        max_exchanges: 2,
        status: DebateStatus::Proposed,
        turns: Vec::new(),
        verdict: None,
    });
    h.deliver(Some(session));
    assert!(matches!(h.screen.center, Center::Debate(_)));
    // The proposal holds the next round; Return stays with the composer.
    h.set_text(h.screen.composer.area, "C の移行コストも比べてください");
    h.screen.tree.set_focus(None);
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Enter);
    assert!(matches!(
        h.drain().as_slice(),
        [Command::Intervene { body, .. }] if body == "C の移行コストも比べてください"
    ));
    let approve = widget_for(&h.screen, &Action::ConfirmDebate);
    click(&mut h.screen, &mut h.text, approve);
    assert!(matches!(
        h.drain().as_slice(),
        [Command::ApproveDebate { .. }]
    ));
}

#[test]
fn the_minutes_read_a_debate_verdict_in_japanese() {
    let session = crate::demo::session();
    let verdicts: Vec<String> = session
        .minutes
        .decisions
        .iter()
        .filter(|item| item.verdict.is_some())
        .map(discussion::model::export::minute_text)
        .collect();
    assert_eq!(verdicts.len(), 1, "{verdicts:?}");
    assert!(
        verdicts[0].starts_with("論点 B の討論: 条件付き合意 — "),
        "{}",
        verdicts[0]
    );
    // The agents keep reading the English record.
    assert!(session.minutes.decisions[1].text.starts_with("Debate on B"));
}

#[test]
fn a_running_stored_discussion_is_shown_but_not_resumed() {
    let screen = Discussion::demo_start();
    let history = crate::demo::history();
    let running = &history[0];
    assert!(running.running);
    assert!(has_widget_for(&screen, &Action::Open(running.dir.clone())));
    assert!(!has_widget_for(
        &screen,
        &Action::Resume(running.dir.clone())
    ));
    let interrupted = &history[1];
    assert!(has_widget_for(
        &screen,
        &Action::Resume(interrupted.dir.clone())
    ));
    let words: Vec<&str> = history
        .iter()
        .filter_map(|summary| {
            summary
                .state
                .as_ref()
                .ok()
                .map(|outline| start::history_state(outline, summary.running))
        })
        .collect();
    assert_eq!(words, ["実行中", "中断", "終了"]);
}
